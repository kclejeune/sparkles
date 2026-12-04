use super::*;

fn sample_request() -> ChangeRequest {
    ChangeRequest {
        id: "r1".into(),
        vocabulary: "onto".into(),
        dataset: "ds".into(),
        dataset_id: uuid::Uuid::new_v4(),
        source: "dev".into(),
        source_id: uuid::Uuid::new_v4(),
        target: "main".into(),
        target_id: uuid::Uuid::new_v4(),
        title: "T".into(),
        description: String::new(),
        author: "user:ed".into(),
        created: now(),
        updated: now(),
        status: Status::Review,
        events: Vec::new(),
        merging: None,
    }
}

#[test]
fn push_event_reserves_the_last_slot_for_terminal_events() {
    let mut r = sample_request();
    for _ in 0..(MAX_EVENTS - 1) {
        let mut e = Event::new(EventKind::Review, "user:rev");
        e.verdict = Some(Verdict::Comment);
        push_event(&mut r, e).unwrap();
    }
    assert_eq!(r.events.len(), MAX_EVENTS - 1);
    let mut extra = Event::new(EventKind::Review, "user:rev");
    extra.verdict = Some(Verdict::Comment);
    assert!(matches!(push_event(&mut r, extra), Err(Refusal::Limit(_))));
    let mut draft = Event::new(EventKind::Status, "user:ed");
    draft.status = Some(Status::Draft);
    assert!(matches!(push_event(&mut r, draft), Err(Refusal::Limit(_))));
    let mut r2 = r.clone();
    let mut rej = Event::new(EventKind::Status, "user:app1");
    rej.status = Some(Status::Rejected);
    push_event(&mut r, rej).unwrap();
    assert_eq!(r.events.len(), MAX_EVENTS);
    let merged = Event::new(EventKind::Merged, "user:app1");
    push_event(&mut r2, merged).unwrap();
    assert_eq!(r2.events.len(), MAX_EVENTS);
}

#[test]
fn member_of_checks_the_exact_entry() {
    let mut p = Principal::local();
    p.kind = Kind::Oidc;
    p.name = Arc::from("alice@example");
    p.info = Arc::new(crate::auth::PrincipalInfo {
        owner: Some(crate::auth::Identity {
            kind: Kind::Oidc,
            name: "alice@example".into(),
            groups: vec!["editors".into()],
            display_name: None,
        }),
        ..Default::default()
    });
    assert!(member_of(&p, "oidc:alice@example"));
    assert!(member_of(&p, "group:editors"));
    assert!(!member_of(&p, "group:ops"));
    assert!(!member_of(&p, "role:admins"));
    assert!(!member_of(&p, "user:alice@example"));
}

#[test]
fn read_shares_one_parsed_body_until_the_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let g = Governance::in_dir(dir.path());
    g.update(|b| -> Result<(), Refusal> {
        b.requests.push(sample_request());
        Ok(())
    })
    .unwrap();
    let a = g.read().unwrap();
    let b = g.read().unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    g.update(|body| -> Result<(), Refusal> {
        body.requests[0].title = "T2".into();
        Ok(())
    })
    .unwrap();
    let c = g.read().unwrap();
    assert!(!Arc::ptr_eq(&a, &c));
    assert_eq!(c.requests[0].title, "T2");
}

#[test]
fn external_atomic_replacement_after_write_is_not_masked_by_cache() {
    let dir = tempfile::tempdir().unwrap();
    let g = Governance::in_dir(dir.path());
    g.set_after_write_hook(Some(Arc::new(|path: &Path| {
        let tmp = path.with_extension("ext.tmp");
        std::fs::write(&tmp, br#"{"format":99,"vocabularies":[],"requests":[]}"#).unwrap();
        std::fs::rename(&tmp, path).unwrap();
    })));
    g.update(|b| -> Result<(), Refusal> {
        b.requests.push(sample_request());
        Ok(())
    })
    .unwrap();
    g.set_after_write_hook(None);
    assert!(matches!(g.read(), Err(Refusal::Unavailable(_))));
}

#[test]
fn prune_preserves_merge_ownership_evidence_needed_by_pending_intents() {
    let did = uuid::Uuid::new_v4();
    let tid = uuid::Uuid::new_v4();
    let make = |id: &str, updated: &str, status: Status| ChangeRequest {
        id: id.into(),
        vocabulary: "v".into(),
        dataset: "ds".into(),
        dataset_id: did,
        source: "dev".into(),
        source_id: uuid::Uuid::new_v4(),
        target: "main".into(),
        target_id: tid,
        title: "T".into(),
        description: String::new(),
        author: "user:ed".into(),
        created: updated.into(),
        updated: updated.into(),
        status,
        events: Vec::new(),
        merging: None,
    };
    let mut body = Body::default();
    // Oldest closed request: merged with commit > t0 (needed by pending intent).
    let mut pinned_commit = make("pinned-commit", "2020-01-01T00:00:00.000Z", Status::Merged);
    let mut ev = Event::new(EventKind::Merged, "user:app1");
    ev.head = Some(5);
    ev.commit = Some(12);
    pinned_commit.events.push(ev);
    body.requests.push(pinned_commit);

    // Second oldest: commit-less historical merge (needed by pending intent).
    let mut pinned_commitless = make(
        "pinned-commitless",
        "2020-01-01T00:00:01.000Z",
        Status::Merged,
    );
    let mut ev = Event::new(EventKind::Merged, "user:app1");
    ev.head = Some(5);
    pinned_commitless.events.push(ev);
    body.requests.push(pinned_commitless);

    // Third oldest: merged at commit <= t0 (outside pending window -> prunable).
    let mut old_safe = make("old-safe", "2020-01-01T00:00:02.000Z", Status::Merged);
    let mut ev = Event::new(EventKind::Merged, "user:app1");
    ev.head = Some(2);
    ev.commit = Some(10);
    old_safe.events.push(ev);
    body.requests.push(old_safe);

    // Pending legacy intent at t0 = 10.
    let mut pending = make("pending-a", "2022-01-01T00:00:00.000Z", Status::Review);
    pending.merging = Some(Merging {
        head: 5,
        by: "user:app1".into(),
        at: now(),
        target: Some(10),
        baseline: false,
        target_bound: false,
    });
    body.requests.push(pending);

    // Fill remaining slots with open requests so only `old-safe` is prunable.
    for i in 0..(MAX_REQUESTS - 3) {
        body.requests.push(make(
            &format!("open-{i}"),
            "2023-01-01T00:00:00.000Z",
            Status::Review,
        ));
    }
    assert_eq!(body.requests.len(), MAX_REQUESTS + 1);
    prune(&mut body).unwrap();
    assert_eq!(body.requests.len(), MAX_REQUESTS);
    assert!(body.requests.iter().any(|r| r.id == "pinned-commit"));
    assert!(body.requests.iter().any(|r| r.id == "pinned-commitless"));
    assert!(!body.requests.iter().any(|r| r.id == "old-safe"));

    // Adding one more request with no prunable closed requests refuses with Limit
    // rather than dropping pinned ownership evidence.
    body.requests
        .push(make("overflow", "2024-01-01T00:00:00.000Z", Status::Review));
    assert!(matches!(prune(&mut body), Err(Refusal::Limit(_))));
    assert!(body.requests.iter().any(|r| r.id == "pinned-commit"));
    assert!(body.requests.iter().any(|r| r.id == "pinned-commitless"));

    // Once the pending intent settles, the pinned requests become prunable again.
    body.requests
        .iter_mut()
        .find(|r| r.id == "pending-a")
        .unwrap()
        .merging = None;
    prune(&mut body).unwrap();
    assert_eq!(body.requests.len(), MAX_REQUESTS);
    assert!(!body.requests.iter().any(|r| r.id == "pinned-commit"));
}

#[test]
fn prune_slot_bound_and_baseline_intents_do_not_pin_unrelated_merges() {
    let did = uuid::Uuid::new_v4();
    let tid = uuid::Uuid::new_v4();
    let make = |id: &str, updated: &str, status: Status| ChangeRequest {
        id: id.into(),
        vocabulary: "v".into(),
        dataset: "ds".into(),
        dataset_id: did,
        source: "dev".into(),
        source_id: uuid::Uuid::new_v4(),
        target: "main".into(),
        target_id: tid,
        title: "T".into(),
        description: String::new(),
        author: "user:ed".into(),
        created: updated.into(),
        updated: updated.into(),
        status,
        events: Vec::new(),
        merging: None,
    };
    let make_merged = |id: &str, updated: &str, commit: Option<u64>| {
        let mut r = make(id, updated, Status::Merged);
        let mut ev = Event::new(EventKind::Merged, "user:app1");
        ev.head = Some(5);
        ev.commit = commit;
        r.events.push(ev);
        r
    };

    // Case 1: Slot-bound intent at target = 10 protects ONLY commit 11 (target + 1).
    // Oldest commit-less merge and later commit 12 must be evicted before younger rejected
    // rows, while exact slot commit 11 stays protected.
    let mut body = Body::default();
    body.requests.push(make_merged(
        "oldest-commitless",
        "2020-01-01T00:00:00.000Z",
        None,
    ));
    body.requests.push(make_merged(
        "older-commit-12",
        "2020-01-01T00:00:01.000Z",
        Some(12),
    ));
    body.requests.push(make_merged(
        "pinned-slot-11",
        "2020-01-01T00:00:02.000Z",
        Some(11),
    ));
    body.requests.push(make(
        "younger-rejected",
        "2020-01-01T00:00:03.000Z",
        Status::Rejected,
    ));
    let mut bound = make("pending-bound", "2022-01-01T00:00:00.000Z", Status::Review);
    bound.merging = Some(Merging {
        head: 5,
        by: "user:app1".into(),
        at: now(),
        target: Some(10),
        baseline: false,
        target_bound: true,
    });
    body.requests.push(bound);
    let fill = MAX_REQUESTS - body.requests.len();
    for i in 0..fill {
        body.requests.push(make(
            &format!("open-{i}"),
            "2023-01-01T00:00:00.000Z",
            Status::Review,
        ));
    }
    assert_eq!(body.requests.len(), MAX_REQUESTS);

    // First overflow evicts `oldest-commitless`, preserving `younger-rejected`.
    body.requests
        .push(make("new-1", "2024-01-01T00:00:00.000Z", Status::Review));
    prune(&mut body).unwrap();
    assert!(!body.requests.iter().any(|r| r.id == "oldest-commitless"));
    assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));

    // Second overflow evicts `older-commit-12` (not the exact target + 1 slot).
    body.requests
        .push(make("new-2", "2024-01-01T00:00:01.000Z", Status::Review));
    prune(&mut body).unwrap();
    assert!(!body.requests.iter().any(|r| r.id == "older-commit-12"));
    assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));

    // Third overflow protects `pinned-slot-11` (exact target + 1 slot) and evicts
    // `younger-rejected` instead.
    body.requests
        .push(make("new-3", "2024-01-01T00:00:02.000Z", Status::Review));
    prune(&mut body).unwrap();
    assert!(body.requests.iter().any(|r| r.id == "pinned-slot-11"));
    assert!(!body.requests.iter().any(|r| r.id == "younger-rejected"));

    // Case 2: Baseline-only intent protects nothing (neither commit-less merges nor
    // exact target + 1 commits).
    let mut body = Body::default();
    body.requests.push(make_merged(
        "oldest-commitless",
        "2020-01-01T00:00:00.000Z",
        None,
    ));
    body.requests.push(make_merged(
        "older-commit-11",
        "2020-01-01T00:00:01.000Z",
        Some(11),
    ));
    body.requests.push(make(
        "younger-rejected",
        "2020-01-01T00:00:02.000Z",
        Status::Rejected,
    ));
    let mut base = make(
        "pending-baseline",
        "2022-01-01T00:00:00.000Z",
        Status::Review,
    );
    base.merging = Some(Merging {
        head: 5,
        by: "user:app1".into(),
        at: now(),
        target: Some(10),
        baseline: true,
        target_bound: false,
    });
    body.requests.push(base);
    let fill = MAX_REQUESTS - body.requests.len();
    for i in 0..fill {
        body.requests.push(make(
            &format!("open-{i}"),
            "2023-01-01T00:00:00.000Z",
            Status::Review,
        ));
    }
    body.requests
        .push(make("new-1", "2024-01-01T00:00:00.000Z", Status::Review));
    body.requests
        .push(make("new-2", "2024-01-01T00:00:01.000Z", Status::Review));
    prune(&mut body).unwrap();
    assert!(!body.requests.iter().any(|r| r.id == "oldest-commitless"));
    assert!(!body.requests.iter().any(|r| r.id == "older-commit-11"));
    assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));

    // Case 3: Adding an overlapping legacy intent still protects the oldest commit-less
    // merge and evicts `younger-rejected` instead.
    let mut body = Body::default();
    body.requests.push(make_merged(
        "oldest-commitless",
        "2020-01-01T00:00:00.000Z",
        None,
    ));
    body.requests.push(make(
        "younger-rejected",
        "2020-01-01T00:00:01.000Z",
        Status::Rejected,
    ));
    let mut bound = make("pending-bound", "2022-01-01T00:00:00.000Z", Status::Review);
    bound.merging = Some(Merging {
        head: 5,
        by: "user:app1".into(),
        at: now(),
        target: Some(10),
        baseline: false,
        target_bound: true,
    });
    body.requests.push(bound);
    let mut legacy = make("pending-legacy", "2022-01-01T00:00:01.000Z", Status::Review);
    legacy.merging = Some(Merging {
        head: 5,
        by: "user:app1".into(),
        at: now(),
        target: Some(10),
        baseline: false,
        target_bound: false,
    });
    body.requests.push(legacy);
    let fill = MAX_REQUESTS - body.requests.len();
    for i in 0..fill {
        body.requests.push(make(
            &format!("open-{i}"),
            "2023-01-01T00:00:00.000Z",
            Status::Review,
        ));
    }
    body.requests
        .push(make("new-1", "2024-01-01T00:00:00.000Z", Status::Review));
    prune(&mut body).unwrap();
    assert!(body.requests.iter().any(|r| r.id == "oldest-commitless"));
    assert!(!body.requests.iter().any(|r| r.id == "younger-rejected"));
}
