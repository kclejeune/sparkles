//! Integration tests for the unified Retained-Position & Replay Contract (`52`, `74`,
//! `467`, `339`) and Write/Publication Baseline (`X06`, `600`, `1490`, `996`, `421`).

use oxrdf::{GraphName, NamedNode, Quad};
use sparkles_core::Error;
use sparkles_core::commit::{CommitKind, WritePathMode};
use sparkles_core::history::{
    Hold, IdempotentOutcome, ReplayCursor, ReplayDomain, ReplayPolicy, ReplaySource,
    ResumeConflict, ResumeDecision, RetainedPosition, classify_resume,
};
use sparkles_core::jobs::{
    PublicationCheckpoint, PublicationRetryCheck, digest_hex, outbox_event_id,
};
use sparkles_core::store::{ChangeLogSettings, ChangesOptions, ControlOwner, Store, StoreOptions};
use std::sync::Arc;
use std::thread;

fn insert_quad(store: &Store, subject: &str) -> sparkles_core::commit::Receipt {
    let mut txn = store.write_with(CommitKind::Update, Default::default());
    let q = Quad::new(
        NamedNode::new(format!("urn:s:{subject}")).unwrap(),
        NamedNode::new("urn:p").unwrap(),
        NamedNode::new(format!("urn:o:{subject}")).unwrap(),
        GraphName::DefaultGraph,
    );
    let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
    assert!(txn.insert(ids).unwrap());
    txn.commit().unwrap()
}

fn persistent_opts(group_commit: bool, change_log: bool) -> StoreOptions {
    StoreOptions {
        group_commit,
        change_log,
        ..Default::default()
    }
}

#[test]
fn cursor_token_replays_across_compaction_and_resumes_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();

    let start_pos = store.retained_position(None);
    assert_eq!(start_pos.commit_seq, 0);
    let start_cursor = ReplayCursor::new(ReplayDomain::History, start_pos);
    let start_token = start_cursor.encode_token().unwrap();

    let r1 = insert_quad(&store, "a");
    let r2 = insert_quad(&store, "b");
    assert!(r2.commit.is_contiguous_after(&r1.commit));

    // Compact to move into a new generation while the token still references gen-0001.
    store.compact().unwrap();
    let r3 = insert_quad(&store, "c");
    assert!(r3.commit.is_contiguous_after(&r2.commit));

    let decoded = start_token.decode().unwrap();
    assert_eq!(decoded, start_cursor);

    let policy = ReplayPolicy::history_feed();
    let opts = ChangesOptions {
        max_commits: 2,
        ..Default::default()
    };

    // Page 1: commits 1..=2
    let p1 = store
        .replay_changes(&decoded, &opts, &policy, None)
        .unwrap();
    assert_eq!(p1.commits.len(), 2);
    assert_eq!(p1.commits[0].commit.seq, 1);
    assert_eq!(p1.commits[1].commit.seq, 2);
    assert!(!p1.caught_up);
    assert_eq!(p1.next_cursor.position.commit_seq, 2);

    // Page 2: resume from opaque token across generation boundary -> commit 3
    let c2 = p1.next_token.decode().unwrap();
    let p2 = store.replay_changes(&c2, &opts, &policy, None).unwrap();
    assert_eq!(p2.commits.len(), 1);
    assert_eq!(p2.commits[0].commit.seq, 3);
    assert!(p2.caught_up);
    assert_eq!(p2.next_cursor.position.commit_seq, 3);

    // Idempotent caught-up resume
    let c3 = p2.next_token.decode().unwrap();
    let p3 = store.replay_changes(&c3, &opts, &policy, None).unwrap();
    assert!(p3.commits.is_empty());
    assert!(p3.caught_up);
    assert_eq!(p3.source, None);
    assert_eq!(p3.next_token, p2.next_token);

    // Idempotent resume classification confirms duplicate vs advance
    assert_eq!(
        classify_resume(&p2.next_cursor.position, &p1.next_cursor.position),
        IdempotentOutcome::Duplicate
    );
    assert_eq!(
        classify_resume(&p1.next_cursor.position, &p2.next_cursor.position),
        IdempotentOutcome::Advance
    );
}

#[test]
fn replay_fence_protects_generations_and_changelog_then_reclaims_on_advance_release_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        group_commit: false,
        change_log: true,
        change_log_segment_bytes: 4096,
        ..Default::default()
    };
    let store = Store::open(dir.path(), opts).unwrap();
    if let Some(log) = store.change_log() {
        log.set_background(false);
    }
    store.set_clock(Arc::new(|| 1_000_000));

    insert_quad(&store, "c1");
    insert_quad(&store, "c2");

    // Pin a replay fence at commit 1 with a 60s TTL.
    let fence_id = uuid::Uuid::new_v4();
    let (fence, created) = store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::Replication,
            "replica:standby-1",
            1,
            None,
            Some(60_000),
        )
        .unwrap();
    assert!(created);
    assert_eq!(fence.pinned_commit, 1);

    // Re-pinning the same id with identical parameters is idempotent.
    let (_, created_again) = store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::Replication,
            "replica:standby-1",
            1,
            None,
            Some(60_000),
        )
        .unwrap();
    assert!(!created_again);

    // Re-pinning the same id with different commit is a conflict.
    assert!(matches!(
        store.pin_replay_fence(
            fence_id,
            ReplayDomain::Replication,
            "replica:standby-1",
            2,
            None,
            Some(60_000),
        ),
        Err(Error::Conflict(_))
    ));

    // Compact multiple times with no retention window: generation covering commit 1 MUST stay.
    // Write enough commits to seal multiple 4096-byte change-log segments.
    store.compact().unwrap();
    for i in 3..=45 {
        insert_quad(
            &store,
            &format!(
                "segment-padding-subject-commit-{i:04}-payload-0123456789abcdef0123456789abcdef"
            ),
        );
    }
    store.compact().unwrap();
    store.flush_change_log().unwrap();

    // Verify generation is held by Hold::Replay("replica:standby-1").
    let hist = store.history();
    assert!(
        hist.generations.iter().any(|g| !g.current
            && g.held_by
                .contains(&Hold::Replay("replica:standby-1".into()))),
        "expected non-current generation held by replay fence, got {:?}",
        hist.generations
    );

    // Tighten change-log retention to keep only 2 commits; fence at commit 1 must protect
    // older sealed segments from eviction!
    let status_fenced = store
        .set_change_log_settings(ChangeLogSettings {
            enabled: Some(true),
            keep_commits: Some(2),
            keep_age_ms: None,
            max_bytes: None,
        })
        .unwrap();
    assert_eq!(
        status_fenced.first,
        Some(1),
        "replay fence must keep change-log segments from commit 1"
    );

    // Replay from commit 1 with require_live_fence + require_exact_state succeeds.
    let cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(fence_id);
    let mut strict = ReplayPolicy::replication();
    strict.require_live_fence = true;
    strict.require_exact_state = true;
    let page = store
        .replay_changes(&cursor, &ChangesOptions::default(), &strict, None)
        .unwrap();
    assert_eq!(page.source, Some(ReplaySource::RetainedGenerations));
    assert_eq!(page.commits.first().unwrap().commit.seq, 2);

    // Advance fence forward (and verify backward regression is refused).
    let advanced = store
        .advance_replay_fence(fence_id, 10, None, Some(60_000))
        .unwrap();
    assert_eq!(advanced.pinned_commit, 10);
    assert!(matches!(
        store.advance_replay_fence(fence_id, 5, None, None),
        Err(Error::Conflict(_))
    ));

    // Advance clock past TTL and run history_tick: fence expires, old generation and
    // old change-log segments are reclaimed!
    store.set_clock(Arc::new(|| 1_100_000));
    let _ = store.history_tick().unwrap();
    assert!(store.replay_fences().is_empty());

    // Live-fence check now fails closed on the expired fence.
    assert!(matches!(
        store.validate_replay_cursor(&cursor, &strict, None),
        Err(Error::PreconditionFailed(_))
    ));

    // After reclamation, resuming from pruned commit 1 without a live fence fails closed
    // with 410 HistoryGone (never silently skips!).
    let mut no_fence_policy = ReplayPolicy::replication();
    no_fence_policy.require_exact_state = true;
    assert!(matches!(
        store.replay_changes(&cursor, &ChangesOptions::default(), &no_fence_policy, None),
        Err(Error::HistoryGone(_))
    ));

    // Change-log segments below head's retention window were also reclaimed once unfenced.
    let status_after = store.change_log_status().unwrap();
    assert!(
        status_after.first.is_some_and(|first| first > 1),
        "expected change-log segments before retention window to be pruned after fence expiry, got {status_after:?}"
    );
}

#[test]
fn in_memory_store_enforces_replay_fences_and_pruned_refusal() {
    let store = Store::in_memory(StoreOptions {
        change_log: false,
        ..Default::default()
    });
    insert_quad(&store, "m1");
    let fence_id = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::History,
            "history:mem",
            1,
            None,
            None,
        )
        .unwrap();

    insert_quad(&store, "m2");
    insert_quad(&store, "m3");
    insert_quad(&store, "m4");

    // Contiguous replay suffix 2..=4 stays readable in memory while fenced even with retention off.
    let cursor = ReplayCursor::new(
        ReplayDomain::History,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(fence_id);
    let page = store
        .replay_changes(
            &cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None,
        )
        .unwrap();
    assert_eq!(page.commits.len(), 3);
    assert_eq!(page.commits[0].commit.seq, 2);
    assert_eq!(page.commits[2].commit.seq, 4);
    assert!(page.caught_up);

    // Releasing the fence drops the held in-memory states; next write trims window and
    // resuming from commit 1 fails closed with HistoryGone.
    assert!(store.release_replay_fence(fence_id));
    insert_quad(&store, "m5");
    assert!(matches!(
        store.replay_changes(
            &cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None,
        ),
        Err(Error::HistoryGone(_))
    ));
}

#[test]
fn lineage_branch_domain_scope_and_control_epoch_mismatches_fail_closed() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let store_a = Store::open(dir_a.path(), persistent_opts(false, true)).unwrap();
    let store_b = Store::open(dir_b.path(), persistent_opts(false, true)).unwrap();
    insert_quad(&store_a, "x");
    insert_quad(&store_b, "y");

    let digest = digest_hex(b"scope:urn:g1");
    let cursor_a = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        store_a.retained_position(Some(4)),
    )
    .with_resume_digest(digest.clone());

    // Foreign dataset -> 409 Conflict (lineage-mismatch)
    assert!(matches!(
        store_b.validate_replay_cursor(&cursor_a, &ReplayPolicy::change_delivery(), Some(4)),
        Err(Error::Conflict(_))
    ));

    // Rotated lineage on same dataset -> 409 Conflict
    let mut rotated = cursor_a.clone();
    rotated.position.epoch.lineage_id = uuid::Uuid::new_v4();
    assert!(matches!(
        store_a.validate_replay_cursor(&rotated, &ReplayPolicy::change_delivery(), Some(4)),
        Err(Error::Conflict(_))
    ));

    // Wrong control epoch -> 409 Conflict (epoch-mismatch)
    assert!(matches!(
        store_a.validate_replay_cursor(&cursor_a, &ReplayPolicy::change_delivery(), Some(5)),
        Err(Error::Conflict(_))
    ));

    // Wrong domain -> 400 Invalid
    assert!(matches!(
        store_a.validate_replay_cursor(&cursor_a, &ReplayPolicy::replication(), Some(4)),
        Err(Error::Invalid(_))
    ));

    // Wrong scope digest -> 412 PreconditionFailed
    let mut scoped_policy = ReplayPolicy::change_delivery();
    scoped_policy.expected_resume_digest = Some(digest_hex(b"scope:urn:g2"));
    assert!(matches!(
        store_a.validate_replay_cursor(&cursor_a, &scoped_policy, Some(4)),
        Err(Error::PreconditionFailed(_))
    ));

    // Exact matching scope digest + epoch -> CaughtUp
    scoped_policy.expected_resume_digest = Some(digest);
    assert!(matches!(
        store_a.validate_replay_cursor(&cursor_a, &scoped_policy, Some(4)),
        Ok(ResumeDecision::CaughtUp { .. })
    ));

    // Cursor ahead of head -> 404 NotFound
    let mut ahead = cursor_a.clone();
    ahead.position.commit_seq = 99;
    assert!(matches!(
        store_a.validate_replay_cursor(&ahead, &ReplayPolicy::change_delivery(), Some(4)),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn control_only_outbox_frames_and_publication_checkpoints_compose_with_replay_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
    store.enable_control().unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // 1. Atomic business quad + control checkpoint commit (WAL v3, Serial write path).
    let op_id = uuid::Uuid::new_v4();
    let payload_digest = digest_hex(b"outbox-batch-1");
    let commit_pos = {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:job:s1").unwrap(),
            NamedNode::new("urn:job:p").unwrap(),
            NamedNode::new("urn:job:o1").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        let stamp = txn.control_stamp().unwrap();
        assert_eq!(stamp.commit, Some(1));
        assert_eq!(stamp.seq, 1);

        let epoch = store.position_epoch(Some(11));
        let pos = RetainedPosition::at_commit(epoch, 1).with_control_seq(stamp.seq);
        let cp = PublicationCheckpoint::new(op_id, pos, true, payload_digest.clone());
        let event_id = outbox_event_id(epoch.dataset_id, epoch.branch_id, "deliveries", 1, 1, 0);
        txn.control_put(
            format!("jobs/checkpoint/{op_id}").as_bytes(),
            cp.encode().unwrap().into(),
        )
        .unwrap();
        txn.control_put(
            format!("jobs/outbox/{event_id}").as_bytes(),
            Arc::from(b"{\"status\":\"pending\"}".as_slice()),
        )
        .unwrap();
        let receipt = txn.commit().unwrap();
        assert!(receipt.committed);
        assert_eq!(receipt.commit.seq, 1);
        pos
    };

    let baseline = store.publication_baseline(Some(11));
    assert!(baseline.control_enabled);
    assert_eq!(baseline.control_follows, Some(1));
    assert_eq!(baseline.position.commit_seq, 1);
    assert_eq!(baseline.position.control_seq, Some(1));

    // Verify stored checkpoint decodes and detects idempotent retry vs conflict.
    let ctrl_state = store.control_state().unwrap();
    let raw_cp = ctrl_state
        .get(format!("jobs/checkpoint/{op_id}").as_bytes())
        .unwrap();
    let decoded_cp = PublicationCheckpoint::decode(raw_cp).unwrap();
    assert_eq!(decoded_cp.position, commit_pos);
    assert_eq!(
        decoded_cp.check_retry(op_id, &payload_digest),
        PublicationRetryCheck::IdempotentReplay
    );
    assert_eq!(
        decoded_cp.check_retry(op_id, &digest_hex(b"tampered")),
        PublicationRetryCheck::DigestConflict
    );

    let cursor_at_1 = ReplayCursor::new(ReplayDomain::ChangeDelivery, baseline.position);

    // 2. Write a control-only frame (e.g. outbox delivery state transition, committed: false).
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        txn.control_put(b"jobs/outbox/ack-1", Arc::from(b"delivered".as_slice()))
            .unwrap();
        let receipt = txn.commit().unwrap();
        assert!(!receipt.committed);
        assert_eq!(receipt.commit.seq, 1);
    }

    // 3. Replay from cursor_at_1 detects ReplayControl (from 2..=2) with no duplicate business commit.
    let decision = store
        .validate_replay_cursor(&cursor_at_1, &ReplayPolicy::change_delivery(), Some(11))
        .unwrap();
    assert_eq!(
        decision,
        ResumeDecision::ReplayControl {
            from_control_seq: 2,
            through_control_seq: 2,
            business_head: 1,
        }
    );

    let page = store
        .replay_changes(
            &cursor_at_1,
            &ChangesOptions::default(),
            &ReplayPolicy::change_delivery(),
            Some(11),
        )
        .unwrap();
    assert!(page.commits.is_empty());
    assert_eq!(page.control_frames_available, Some((2, 2)));
    assert_eq!(page.next_cursor.position.commit_seq, 1);
    assert_eq!(page.next_cursor.position.control_seq, Some(2));
    assert!(page.caught_up);

    // Second call from next_cursor is a pure idempotent CaughtUp no-op.
    let again = store
        .replay_changes(
            &page.next_cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::change_delivery(),
            Some(11),
        )
        .unwrap();
    assert!(again.caught_up);
    assert_eq!(again.control_frames_available, None);

    // Contradictory dual-sequence coordinate is classified as Conflict.
    let bad = RetainedPosition::at_commit(store.position_epoch(Some(11)), 2).with_control_seq(1);
    assert_eq!(
        classify_resume(&page.next_cursor.position, &bad),
        IdempotentOutcome::Conflict(ResumeConflict::CoordinateRegression)
    );
}

#[test]
fn gap_and_bulk_summary_refusal_respects_policy_strictness() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        group_commit: false,
        change_log: true,
        bulk_threshold: 10,
        change_log_bulk_max_quads: 50,
        ..Default::default()
    };
    let store = Store::open(dir.path(), opts).unwrap();
    if let Some(log) = store.change_log() {
        log.set_background(false);
    }

    insert_quad(&store, "s1"); // commit 1
    // Bulk load of 60 quads (> change_log_bulk_max_quads = 50) -> recorded as Summary in change log!
    let nt = dir.path().join("bulk.nt");
    let body: String = (0..60)
        .map(|i| format!("<urn:b:{i:04}> <urn:p> <urn:o:{i:04}> .\n"))
        .collect();
    std::fs::write(&nt, body).unwrap();
    store
        .load(&[sparkles_core::io::Source::from_path(&nt, None).unwrap()])
        .unwrap(); // commit 2 (bulk summary)
    assert!(store.commit(2).unwrap().bulk);
    insert_quad(&store, "s3"); // commit 3
    store.compact().unwrap(); // drop old generations so replay must come from change log
    store.flush_change_log().unwrap();

    // Cursor at commit 1: next commit is 2 (the Summary commit).
    let epoch = store.position_epoch(None);
    let strict_cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(epoch, 1),
    );
    assert!(
        matches!(
            store.replay_changes(
                &strict_cursor,
                &ChangesOptions::default(),
                &ReplayPolicy::replication(),
                None,
            ),
            Err(Error::HistoryGone(_))
        ),
        "strict replication policy must refuse counts-only bulk summary commits"
    );

    // Lenient history feed policy accepts summary commit with !complete().
    let feed_cursor =
        ReplayCursor::new(ReplayDomain::History, RetainedPosition::at_commit(epoch, 1));
    let page = store
        .replay_changes(
            &feed_cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None,
        )
        .unwrap();
    assert_eq!(page.source, Some(ReplaySource::ChangeLog));
    assert_eq!(page.commits.len(), 2);
    assert_eq!(page.commits[0].commit.seq, 2);
    assert!(!page.commits[0].complete());
    assert_eq!(page.commits[1].commit.seq, 3);
    assert!(page.commits[1].complete());

    // Now create an actual unrecorded gap by turning the change log off for commit 4,
    // turning it back on for commit 5, and compacting.
    store
        .set_change_log_settings(ChangeLogSettings {
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
    insert_quad(&store, "gap4"); // commit 4 (unrecorded)
    store
        .set_change_log_settings(ChangeLogSettings {
            enabled: Some(true),
            ..Default::default()
        })
        .unwrap();
    insert_quad(&store, "after5"); // commit 5 (recorded)
    store.compact().unwrap();
    store.flush_change_log().unwrap();

    // Resuming from commit 3 hits the unrecorded gap at commit 4 and fails closed even
    // under lenient history feed policy!
    let at_3 = ReplayCursor::new(ReplayDomain::History, RetainedPosition::at_commit(epoch, 3));
    assert!(
        matches!(
            store.replay_changes(
                &at_3,
                &ChangesOptions::default(),
                &ReplayPolicy::history_feed(),
                None,
            ),
            Err(Error::HistoryGone(_))
        ),
        "unrecorded gap must fail closed under every replay policy"
    );
}

#[test]
fn group_commit_write_baseline_produces_contiguous_replayable_commits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path(), persistent_opts(true, true)).unwrap());

    let before = store.publication_baseline(None);
    assert!(before.group_commit_enabled);
    assert_eq!(before.default_write_mode, WritePathMode::GroupCommit);
    assert!(!WritePathMode::GroupCommit.drains_group_commit());
    assert!(WritePathMode::Serial.drains_group_commit());
    assert!(WritePathMode::ControlOnly.drains_group_commit());
    assert!(!WritePathMode::ControlOnly.advances_commit_seq());
    assert!(WritePathMode::ControlOnly.may_advance_control_seq());
    assert_eq!(before.replay_fences.active_fences, 0);

    let start = ReplayCursor::new(ReplayDomain::History, before.position);

    // Concurrent small writes exercising caller-led group commit (`X06`/`600`/`996`).
    let mut handles = Vec::new();
    for worker in 0..4 {
        let s = store.clone();
        handles.push(thread::spawn(move || {
            let mut receipts = Vec::new();
            for i in 0..5 {
                receipts.push(insert_quad(&s, &format!("w{worker}-{i}")));
            }
            receipts
        }));
    }
    let mut all_commits = Vec::new();
    for h in handles {
        all_commits.extend(h.join().unwrap().into_iter().map(|r| r.commit));
    }
    all_commits.sort_by_key(|c| c.seq);
    assert_eq!(all_commits.len(), 20);
    for pair in all_commits.windows(2) {
        assert!(pair[1].is_contiguous_after(&pair[0]));
    }

    let after = store.publication_baseline(None);
    assert_eq!(after.position.commit_seq, 20);
    assert_eq!(after.replay_fences.active_fences, 0);

    // Replay all 20 commits cleanly from commit 0.
    let page = store
        .replay_changes(
            &start,
            &ChangesOptions {
                max_commits: 50,
                ..Default::default()
            },
            &ReplayPolicy::history_feed(),
            None,
        )
        .unwrap();
    assert_eq!(page.commits.len(), 20);
    assert!(page.caught_up);
    assert_eq!(page.next_cursor.position.commit_seq, 20);
    for (idx, cc) in page.commits.iter().enumerate() {
        assert_eq!(cc.commit.seq, (idx + 1) as u64);
        assert!(cc.complete());
        assert_eq!(cc.added, 1);
    }
}
