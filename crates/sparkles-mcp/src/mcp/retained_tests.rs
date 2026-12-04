use super::*;
use sparkles::sparql::pool::{PoolGrant, QueryPool};
use std::sync::atomic::{AtomicBool, Ordering};

fn fixture(limit: u64) -> (Preparation, Arc<PoolGrant>, Arc<QueryPool>, Arc<AtomicBool>) {
    let pool = QueryPool::new(16 << 20);
    let grant = Arc::new(pool.empty_grant());
    let cancel = Arc::new(AtomicBool::new(false));
    let preparation =
        Preparation::with_grant(Control::with_cancel(cancel.clone()), limit, grant.clone())
            .unwrap();
    (preparation, grant, pool, cancel)
}

fn err_ctx() -> ErrorContext<'static> {
    ErrorContext {
        timeout_secs: 30.0,
        max_timeout_secs: 60.0,
        prefix_names: &[],
        request_id: "9",
    }
}

#[test]
fn complete_mcp_frame_slices_retain_real_bytes_and_credit_until_final_free() {
    let (prep, grant, pool, _) = fixture(4 << 20);
    let budget = NativeBudget::from_preparation(&prep).unwrap();
    let text = budget.text(&"x".repeat(64 << 10)).unwrap();
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Retained(CompactPage::Table(text))),
        &prep,
        true,
        &err_ctx(),
    )
    .unwrap();
    let body_held = grant.used();
    let staged = StagedResponse::Tool {
        id: RequestId::Number(9),
        result: retained,
    };
    let frame = staged.encode_frame(Framing::Json).unwrap();
    assert!(grant.used() >= body_held + frame.len() as u64);
    let expected: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(expected["id"], 9);
    assert_eq!(expected["result"]["resultType"], "complete");
    assert_eq!(expected["result"]["isError"], false);
    assert_eq!(
        expected["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .len(),
        64 << 10
    );
    let last = frame.slice(1..frame.len() - 1);
    drop(frame);
    drop(staged);
    drop(budget);
    drop(prep);
    assert!(grant.used() >= last.len() as u64);
    assert_eq!(last[0], b'"');
    drop(last);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn real_mcp_frame_cancel_and_invalid_event_id_publish_no_unpaid_fallback() {
    let (prep, grant, pool, cancel) = fixture(4 << 20);
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Structured(serde_json::json!({"rows": [["ok"]]}))),
        &prep,
        false,
        &err_ctx(),
    )
    .unwrap();
    let staged = StagedResponse::Tool {
        id: RequestId::Number(2),
        result: retained,
    };
    let before = grant.used();
    let err = staged
        .encode_frame(Framing::Sse {
            event_id: Some("bad\nid"),
            retry: None,
        })
        .unwrap_err();
    assert!(matches!(err, Error::Io(e) if e.kind() == io::ErrorKind::InvalidInput));
    assert_eq!(grant.used(), before);
    cancel.store(true, Ordering::SeqCst);
    let err = staged.encode_frame(Framing::Json).unwrap_err();
    assert!(matches!(err, Error::Cancelled));
    assert_eq!(grant.used(), before);
    drop(staged);
    drop(prep);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn into_frame_or_error_refuses_cleanly_and_releases_credit_on_tight_budget() {
    // Enough room for the 64 KiB text, not enough for a second 64 KiB wire frame.
    let (prep, grant, pool, _) = fixture(96 << 10);
    let budget = NativeBudget::from_preparation(&prep).unwrap();
    let text = budget.text(&"z".repeat(64 << 10)).unwrap();
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Retained(CompactPage::Table(text))),
        &prep,
        true,
        &err_ctx(),
    )
    .unwrap();
    let staged = StagedResponse::Tool {
        id: RequestId::Number(7),
        result: retained,
    };
    drop(budget);
    drop(prep);
    let frame = staged.into_frame_or_error(Framing::Json, 30.0);
    // All retained credit was released before building the tiny error frame.
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
    let v: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(v["id"], 7);
    assert_eq!(v["result"]["isError"], true);
    assert_eq!(
        v["result"]["_meta"]["io.github.kclejeune.sparkles/error"]["code"],
        "budget-memory"
    );
}

#[test]
fn response_slot_close_drops_parked_and_rejects_late_park() {
    let (prep, grant, pool, _) = fixture(4 << 20);
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Text("a".repeat(64 << 10))),
        &prep,
        true,
        &err_ctx(),
    )
    .unwrap();
    let slot = ResponseSlot::open();
    slot.park(StagedResponse::Tool {
        id: RequestId::Number(1),
        result: retained,
    });
    drop(prep);
    assert!(grant.used() >= (64 << 10));
    slot.close();
    assert_eq!(grant.used(), 0);
    // Late park after close drops immediately.
    let prep2 = Preparation::with_grant(Control::default(), 4 << 20, grant.clone()).unwrap();
    let retained2 = RetainedCallResult::from_outcome(
        Ok(Outcome::Text("b".repeat(64 << 10))),
        &prep2,
        true,
        &err_ctx(),
    )
    .unwrap();
    drop(prep2);
    slot.park(StagedResponse::Tool {
        id: RequestId::Number(2),
        result: retained2,
    });
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn completed_task_wire_includes_outer_result_type_and_enforces_query_memory_bytes() {
    // 96 KiB cap: retains 64 KiB payload, so fresh_frame_budget must NOT allow another 64 KiB!
    let (prep, grant, pool, _) = fixture(96 << 10);
    let budget = NativeBudget::from_preparation(&prep).unwrap();
    let text = budget.text(&"k".repeat(64 << 10)).unwrap();
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Retained(CompactPage::Table(text))),
        &prep,
        true,
        &err_ctx(),
    )
    .unwrap();
    drop(budget);
    drop(prep);
    let task = Task::new(
        "t-1".to_string(),
        rmcp::model::TaskStatus::Completed,
        "2026-01-01T00:00:00Z".to_string(),
        "2026-01-01T00:00:00Z".to_string(),
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let frame_budget = retained
        .fresh_frame_budget(Control::with_cancel(cancel.clone()))
        .unwrap();
    let staged = StagedResponse::TaskCompleted {
        id: RequestId::Number(3),
        task: Box::new(task.clone()),
        result: retained.clone(),
        frame_budget,
        cancel,
    };
    // Encoding the >64 KiB wire frame on top of the 64 KiB retained payload exceeds 96 KiB!
    let err = staged.encode_frame(Framing::Json).unwrap_err();
    assert!(matches!(
        err,
        Error::BudgetExceeded(b) if b.kind == sparkles::BudgetKind::Memory
    ));
    drop(staged);
    drop(retained);
    drop(grant);
    assert_eq!(pool.granted(), 0);

    // With enough room, CompletedTaskWire emits outer `resultType: "complete"`.
    let (prep, grant, pool, _) = fixture(4 << 20);
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Text("hello".to_string())),
        &prep,
        true,
        &err_ctx(),
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let frame_budget = retained
        .fresh_frame_budget(Control::with_cancel(cancel.clone()))
        .unwrap();
    let staged = StagedResponse::TaskCompleted {
        id: RequestId::Number(4),
        task: Box::new(task),
        result: retained,
        frame_budget,
        cancel,
    };
    let frame = staged.encode_frame(Framing::Json).unwrap();
    let v: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(v["result"]["resultType"], "complete", "{v}");
    assert_eq!(v["result"]["taskId"], "t-1");
    assert_eq!(v["result"]["status"], "completed");
    assert_eq!(v["result"]["result"]["resultType"], "complete");
    assert_eq!(v["result"]["result"]["content"][0]["text"], "hello");
    drop((frame, staged, prep, grant));
    assert_eq!(pool.granted(), 0);
}

#[test]
fn detailed_tool_error_cannot_bypass_memory_budget_uncredited() {
    let (prep, grant, pool, _) = fixture(8 << 10);
    let huge_errors: Vec<Value> = (0..200)
        .map(|i| serde_json::json!({"code": "e", "message": format!("problem-{i}-{}", "x".repeat(80))}))
        .collect();
    let detailed = ToolError::new("invalid-facts", 422, "200 checks failed")
        .hint("fix all errors")
        .data(serde_json::json!({ "errors": huge_errors }));
    let err = RetainedCallResult::from_outcome(Err(detailed), &prep, true, &err_ctx())
        .err()
        .expect("must refuse oversized detailed ToolError");
    assert_eq!(&*err.code, "budget-memory");
    assert!(
        err.data.is_none(),
        "must not attach unbounded original data"
    );
    drop((prep, grant));
    assert_eq!(pool.granted(), 0);
}

#[test]
fn sse_data_handles_crlf_as_single_line_break_and_uncredited_skips_bad_event_id() {
    let mut out = Vec::new();
    {
        let mut sse = SseData {
            writer: &mut out,
            prev_cr: false,
        };
        sse.write_all(b"a\r\nb\r").unwrap();
        sse.write_all(b"\nc\nd").unwrap();
    }
    assert_eq!(out, b"a\ndata: b\ndata: c\ndata: d");

    let frame = encode_uncredited_framing(
        &serde_json::json!({"ok": true}),
        Framing::Sse {
            event_id: Some("bad\nid"),
            retry: None,
        },
    );
    let s = String::from_utf8(frame.to_vec()).unwrap();
    assert!(
        !s.contains("id:"),
        "invalid event_id must not be emitted: {s:?}"
    );
}

#[test]
fn bounded_why_empty_summary_enforces_2kib_cap_on_max_and_escape_heavy_inputs() {
    // 1. Plain ASCII at max individual field caps previously serialized to 2096 B > 2048 B.
    let ascii_steps: Vec<Value> = (0..8)
        .map(|i| {
            serde_json::json!({
                "kind": "k".repeat(64),
                "text": format!("step-{i}-{}", "a".repeat(256)),
                "solutions": false,
            })
        })
        .collect();
    let ascii_input = serde_json::json!({
        "dataset": "d".repeat(256),
        "commit": u64::MAX,
        "empty": true,
        "complete": false,
        "message": "m".repeat(512),
        "steps": ascii_steps,
        "prefixes": { "ex": "http://example.org/" },
    });
    let ascii_summary = bounded_why_empty_summary(&ascii_input).expect("incomplete summary");
    let ascii_wire = serde_json::to_vec(&ascii_summary).unwrap();
    assert!(
        ascii_wire.len() <= MAX_WHY_EMPTY_SUMMARY_BYTES,
        "ASCII summary exceeded 2 KiB cap: {} bytes",
        ascii_wire.len()
    );
    assert_eq!(ascii_summary["complete"], false);

    // 2. Escape-heavy SPARQL literals (quotes, backslashes, control chars, UTF-8).
    let escaped_text = "\"\\\n\r\t\u{0000}\u{001f}é🚀".repeat(40);
    let escaped_steps: Vec<Value> = (0..8)
        .map(|_| {
            serde_json::json!({
                "kind": "\"\\\u{0001}pattern".repeat(8),
                "text": escaped_text,
                "solutions": Value::Null,
            })
        })
        .collect();
    let escaped_input = serde_json::json!({
        "dataset": "\"\\\u{0000}ds".repeat(40),
        "commit": 42,
        "empty": Value::Null,
        "complete": false,
        "message": "\"\\\n\u{0000}msg".repeat(60),
        "steps": escaped_steps,
    });
    let escaped_summary = bounded_why_empty_summary(&escaped_input).expect("escape-heavy summary");
    let escaped_wire = serde_json::to_vec(&escaped_summary).unwrap();
    assert!(
        escaped_wire.len() <= MAX_WHY_EMPTY_SUMMARY_BYTES,
        "escape-heavy summary exceeded 2 KiB cap: {} bytes",
        escaped_wire.len()
    );
    assert_eq!(escaped_summary["complete"], false);
}

#[test]
fn abandoned_task_poll_re_trims_grant_and_keeps_task_readable() {
    let (prep, grant, pool, _) = fixture(4 << 20);
    let retained = RetainedCallResult::from_outcome(
        Ok(Outcome::Text("small completed payload".to_string())),
        &prep,
        true,
        &err_ctx(),
    )
    .unwrap();
    drop(prep);
    retained.trim_grant();
    let pre_poll_granted = grant.granted();
    assert!(
        pre_poll_granted < (64 << 10),
        "expected trimmed task grant, got {pre_poll_granted}"
    );

    // 1. Early drop of `fresh_frame_budget` (e.g. cancelled before parking) re-trims grant.
    let budget = retained.fresh_frame_budget(Control::none()).unwrap();
    assert!(
        grant.granted() > pre_poll_granted,
        "fresh_frame_budget should grow grant to a granule during poll"
    );
    drop(budget);
    assert_eq!(
        grant.granted(),
        pre_poll_granted,
        "dropping abandoned TaskFrameBudget must restore pre-poll grant"
    );

    // 2. Closing a parked `StagedResponse::TaskCompleted` before `into_frame_or_error`
    //    also restores the pre-poll grant, and the retained task remains readable.
    let task = Task::new(
        "t-trim".to_string(),
        rmcp::model::TaskStatus::Completed,
        "2026-01-01T00:00:00Z".to_string(),
        "2026-01-01T00:00:00Z".to_string(),
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let budget2 = retained
        .fresh_frame_budget(Control::with_cancel(cancel.clone()))
        .unwrap();
    assert!(grant.granted() > pre_poll_granted);
    let slot = ResponseSlot::open();
    slot.park(StagedResponse::TaskCompleted {
        id: RequestId::Number(11),
        task: Box::new(task.clone()),
        result: retained.clone(),
        frame_budget: budget2,
        cancel: cancel.clone(),
    });
    slot.close();
    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(
        grant.granted(),
        pre_poll_granted,
        "closing parked TaskCompleted must restore pre-poll grant"
    );

    // Task remains readable via a subsequent poll and trims back after frame drop.
    let budget3 = retained.fresh_frame_budget(Control::none()).unwrap();
    let staged3 = StagedResponse::TaskCompleted {
        id: RequestId::Number(12),
        task: Box::new(task),
        result: retained.clone(),
        frame_budget: budget3,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let frame = staged3.into_frame_or_error(Framing::Json, 30.0);
    let v: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(
        v["result"]["result"]["content"][0]["text"],
        "small completed payload"
    );
    drop(frame);
    assert_eq!(grant.granted(), pre_poll_granted);

    drop((retained, grant));
    assert_eq!(pool.granted(), 0);
}

#[test]
fn response_slot_cancel_hook_fires_only_on_close_or_already_closed() {
    let fired = Arc::new(AtomicBool::new(false));
    let slot = ResponseSlot::open();
    let f = fired.clone();
    assert!(slot.arm_cancel_hook(move || f.store(true, Ordering::SeqCst)));
    // Normal take() disarms the hook without running it.
    assert!(slot.take().is_none());
    assert!(!fired.load(Ordering::SeqCst));

    // Arming on an already-closed slot runs the hook immediately and returns false.
    let f2 = fired.clone();
    assert!(!slot.arm_cancel_hook(move || f2.store(true, Ordering::SeqCst)));
    assert!(fired.load(Ordering::SeqCst));

    // close() runs an armed hook on an open slot.
    let fired2 = Arc::new(AtomicBool::new(false));
    let slot2 = ResponseSlot::open();
    let f3 = fired2.clone();
    assert!(slot2.arm_cancel_hook(move || f3.store(true, Ordering::SeqCst)));
    slot2.close();
    assert!(fired2.load(Ordering::SeqCst));
}

fn child_admits(prep: &Preparation) -> bool {
    prep.child_with_control(Control::none())
        .and_then(|child| NativeBudget::from_preparation(&child))
        .is_ok()
}

/// Fill `prep` to its limit, then free 64-byte blockers until a fresh-control child
/// admits, so a poll admits its child budget but cannot fit any receipt frame.
fn block_to_child_headroom(prep: &Preparation) -> (NativeBudget, Vec<NativeReservation>) {
    let blocker = NativeBudget::from_preparation(prep).unwrap();
    let mut blockers = Vec::new();
    for step in [4096u64, 64] {
        while let Ok(r) = blocker.reserve(step) {
            blockers.push(r);
        }
    }
    while !child_admits(prep) {
        blockers
            .pop()
            .expect("child admission fits within the preparation limit");
    }
    (blocker, blockers)
}

/// Trim and record the grant, after proving that a poll's child admission grows it,
/// so a later equality with this value shows the poll's charges were trimmed away.
fn pre_poll_grant(prep: &Preparation, grant: &PoolGrant) -> u64 {
    prep.trim_grant();
    let pre_poll = grant.granted();
    let probe = prep
        .child_with_control(Control::none())
        .and_then(|child| NativeBudget::from_preparation(&child))
        .unwrap();
    assert!(
        grant.granted() > pre_poll,
        "a poll's child admission must grow the trimmed grant"
    );
    drop(probe);
    prep.trim_grant();
    assert_eq!(grant.granted(), pre_poll);
    pre_poll
}

fn completed_task(id: &str) -> Task {
    Task::new(
        id.to_string(),
        rmcp::model::TaskStatus::Completed,
        "2026-01-01T00:00:00Z".to_string(),
        "2026-01-01T00:00:00Z".to_string(),
    )
}

#[test]
fn fallback_polls_restore_pre_poll_grant_after_slot_delivery_and_rejection() {
    let (prep, grant, pool, _) = fixture(1 << 20);
    let receipt = serde_json::json!({
        "written": {"committed": true, "commit": 7},
        "truncated": true,
    });
    let pre_budget = NativeBudget::from_preparation(&prep).unwrap();
    let slot = Arc::new(Mutex::new(Some(
        pre_budget
            .reserve(COMPACT_CLASSIFY_RECEIPT_RESERVE)
            .unwrap(),
    )));
    let full = serde_json::json!({
        "written": {"committed": true, "commit": 7},
        "payload": "p".repeat(32 << 10),
    });
    let retained = RetainedCallResult::from_structured_ref_with_fallback(
        &full,
        &prep,
        true,
        Some(CommittedFallback {
            receipt: receipt.clone(),
            reserve: Some(slot.clone()),
        }),
    )
    .unwrap();
    let (blocker, mut blockers) = block_to_child_headroom(&prep);
    let pre_poll = pre_poll_grant(&prep, &grant);
    let fallback = |id: i64| StagedResponse::TaskFallback {
        id: RequestId::Number(id),
        task: Box::new(completed_task("t-fallback")),
        receipt: receipt.clone(),
        modern: true,
        control: Control::none(),
        reserve: Some(slot.clone()),
        trim_on_drop: prep.clone(),
    };

    // 1. `TaskCompleted` whose full frame refuses delivers the compact receipt from
    //    the slot, and its cloned child budget is trimmed before the frame idles.
    let frame_budget = retained.fresh_frame_budget(Control::none()).unwrap();
    let frame = StagedResponse::TaskCompleted {
        id: RequestId::Number(1),
        task: Box::new(completed_task("t-completed")),
        result: retained.clone(),
        frame_budget,
        cancel: Arc::new(AtomicBool::new(false)),
    }
    .into_frame_or_error(Framing::Json, 30.0);
    let v: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(v["result"]["result"]["structuredContent"], receipt, "{v}");
    assert!(slot.lock().is_none(), "the receipt must come from the slot");
    assert_eq!(
        grant.granted(),
        pre_poll,
        "a slot-delivered TaskCompleted frame must not leave the poll's child slack"
    );

    // 2. A `TaskFallback` poll rejected while the slot is occupied trims its admitted
    //    child budget before returning the bounded error frame.
    let rejected = fallback(2).into_frame_or_error(Framing::Json, 30.0);
    let v: Value = serde_json::from_slice(&rejected).unwrap();
    assert!(v["error"].is_object(), "{v}");
    assert_eq!(
        grant.granted(),
        pre_poll,
        "a rejected TaskFallback poll must not leave the poll's child slack"
    );
    drop(rejected);
    drop(frame);
    assert!(
        slot.lock().is_some(),
        "dropping the frame restores the slot"
    );
    assert_eq!(grant.granted(), pre_poll);

    // 3. A `TaskFallback` poll delivered from the slot trims its retry budget while
    //    the frame is still alive, and dropping the frame leaves the grant unchanged.
    let frame = fallback(3).encode_frame(Framing::Json).unwrap();
    assert!(slot.lock().is_none(), "the receipt must come from the slot");
    assert_eq!(
        grant.granted(),
        pre_poll,
        "a slot-delivered TaskFallback frame must not leave the retry's slack"
    );

    // 4. With room for the parent header but not the child context, a rejected
    //    `TaskFallback` retry still trims the header's growth of the grant.
    while child_admits(&prep) {
        blockers.push(blocker.reserve(64).unwrap());
    }
    drop(
        blocker
            .reserve(512)
            .expect("room for the 512-byte parent header"),
    );
    prep.trim_grant();
    let header_only = grant.granted();
    let rejected = fallback(4).into_frame_or_error(Framing::Json, 30.0);
    let v: Value = serde_json::from_slice(&rejected).unwrap();
    assert!(v["error"].is_object(), "{v}");
    assert_eq!(
        grant.granted(),
        header_only,
        "a refused child admission must not leave the header's growth behind"
    );
    drop(rejected);
    drop(frame);
    assert!(slot.lock().is_some());
    assert_eq!(grant.granted(), header_only);

    drop((blockers, blocker, retained, slot, pre_budget, prep));
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

/// A `TaskFallback` whose poll was cancelled and which has no receipt slot, so every
/// credited attempt refuses and the transport must build its uncredited error frame.
fn refused_fallback(id: RequestId) -> (StagedResponse, Arc<QueryPool>) {
    let (prep, _grant, pool, _) = fixture(1 << 20);
    let staged = StagedResponse::TaskFallback {
        id,
        task: Box::new(completed_task("t-refused")),
        receipt: serde_json::json!({"written": {"committed": true}}),
        modern: true,
        control: Control::with_cancel(Arc::new(AtomicBool::new(true))),
        reserve: None,
        trim_on_drop: prep,
    };
    (staged, pool)
}

#[test]
fn uncredited_error_frame_echoes_only_a_bounded_request_id() {
    let string_id = |s: String| RequestId::String(s.into());
    // The encoded ID of `n` plain characters is `n + 2` bytes with its quotes.
    let at_bound = "a".repeat(MAX_UNCREDITED_ID_BYTES - 2);
    let (staged, _pool) = refused_fallback(string_id(at_bound.clone()));
    let frame = staged.into_frame_or_error(Framing::Json, 30.0);
    let v: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(v["id"], at_bound.as_str(), "an ID at the bound is echoed");
    assert!(v["error"].is_object(), "{v}");

    let over = [
        "a".repeat(MAX_UNCREDITED_ID_BYTES - 1),
        "a".repeat(8192),
        // 200 raw bytes that encode as 1,202 bytes of `\u0001` escapes.
        "\u{1}".repeat(200),
    ];
    for id in over {
        let (staged, _pool) = refused_fallback(string_id(id));
        let frame = staged.into_frame_or_error(Framing::Json, 30.0);
        assert!(
            frame.len() <= 1024,
            "an unadmitted error frame must stay bounded: {} bytes",
            frame.len()
        );
        let v: Value = serde_json::from_slice(&frame).unwrap();
        assert!(v["id"].is_null(), "an oversized ID is not echoed: {v}");
        assert!(v["error"].is_object(), "{v}");
    }
    let (staged, _pool) = refused_fallback(RequestId::Number(5));
    let v: Value =
        serde_json::from_slice(&staged.into_frame_or_error(Framing::NdJson, 30.0)).unwrap();
    assert_eq!(v["id"], 5);
}
