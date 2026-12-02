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
    assert_eq!(page.head_position.control_seq, Some(2));
    // Business replay does NOT deliver control frames, so it must preserve control_seq = 1
    // and report caught_up = false until a retained control reader delivers frame 2.
    assert_eq!(page.next_cursor.position.commit_seq, 1);
    assert_eq!(page.next_cursor.position.control_seq, Some(1));
    assert!(!page.caught_up);

    // Deliver the retained control frame explicitly through replay_control_frames.
    let ctrl_page = store
        .replay_control_frames(
            &page.next_cursor,
            10,
            &ReplayPolicy::change_delivery(),
            Some(11),
        )
        .unwrap();
    assert_eq!(ctrl_page.frames.len(), 1);
    assert_eq!(ctrl_page.frames[0].seq, 2);
    assert_eq!(ctrl_page.frames[0].follows, 1);
    assert_eq!(ctrl_page.next_cursor.position.commit_seq, 1);
    assert_eq!(ctrl_page.next_cursor.position.control_seq, Some(2));
    assert!(ctrl_page.caught_up);

    // Subsequent call from ctrl_page.next_cursor is a pure idempotent CaughtUp no-op.
    let again = store
        .replay_changes(
            &ctrl_page.next_cursor,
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
        classify_resume(&ctrl_page.next_cursor.position, &bad),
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

#[test]
fn interleaved_control_lagged_heads_and_checkpoint_pruning_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
    store.enable_control().unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Commit 1 + control frame 1 (follows = 1)
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:ic:s1").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:ic:o1").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/f1", Arc::from(b"v1".as_slice()))
            .unwrap();
        let r = txn.commit().unwrap();
        assert!(r.committed);
        assert_eq!(r.commit.seq, 1);
    }
    let start_pos = store.retained_position(Some(21));
    assert_eq!(start_pos.commit_seq, 1);
    assert_eq!(start_pos.control_seq, Some(1));
    let cursor_1_1 = ReplayCursor::new(ReplayDomain::ChangeDelivery, start_pos);

    // Control-only frame 2 (follows = 1), followed by business commit 2 (no control frame)
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        txn.control_put(b"jobs/f2", Arc::from(b"v2".as_slice()))
            .unwrap();
        let r = txn.commit().unwrap();
        assert!(!r.committed);
        assert_eq!(r.commit.seq, 1);
    }
    let r2 = insert_quad(&store, "ic-biz-2");
    assert_eq!(r2.commit.seq, 2);

    // 1. Interleaved control-only + business write: business replay delivers commit 2
    //    but MUST preserve control_seq = Some(1) and report caught_up = false.
    let biz_page = store
        .replay_changes(
            &cursor_1_1,
            &ChangesOptions::default(),
            &ReplayPolicy::change_delivery(),
            Some(21),
        )
        .unwrap();
    assert_eq!(biz_page.commits.len(), 1);
    assert_eq!(biz_page.commits[0].commit.seq, 2);
    assert_eq!(biz_page.next_cursor.position.commit_seq, 2);
    assert_eq!(biz_page.next_cursor.position.control_seq, Some(1));
    assert_eq!(biz_page.head_position.commit_seq, 2);
    assert_eq!(biz_page.head_position.control_seq, Some(2));
    assert!(!biz_page.caught_up);

    // 2. Lagged interval spanning multiple business heads:
    //    Commit 3 + control frame 3 (follows = 3), control-only frame 4 (follows = 3),
    //    business commit 4.
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:ic:s3").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:ic:o3").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/f3", Arc::from(b"v3".as_slice()))
            .unwrap();
        let r = txn.commit().unwrap();
        assert!(r.committed);
        assert_eq!(r.commit.seq, 3);
    }
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        txn.control_put(b"jobs/f4", Arc::from(b"v4".as_slice()))
            .unwrap();
        let r = txn.commit().unwrap();
        assert!(!r.committed);
        assert_eq!(r.commit.seq, 3);
    }
    let r4 = insert_quad(&store, "ic-biz-4");
    assert_eq!(r4.commit.seq, 4);

    // Pair (commit=1, control=3) where frame 3 followed commit 3 MUST fail closed.
    let bad_pair = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(21)), 1).with_control_seq(3),
    );
    assert!(matches!(
        store.validate_replay_cursor(&bad_pair, &ReplayPolicy::change_delivery(), Some(21)),
        Err(Error::Conflict(_))
    ));
    let bad_head_pair = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(21)), 2).with_control_seq(4),
    );
    assert!(matches!(
        store.validate_replay_cursor(&bad_head_pair, &ReplayPolicy::change_delivery(), Some(21)),
        Err(Error::Conflict(_))
    ));

    // Replay business commits 3..=4 from (2, 1) -> (4, 1), then deliver frames 2, 3, 4.
    let biz_page2 = store
        .replay_changes(
            &biz_page.next_cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::change_delivery(),
            Some(21),
        )
        .unwrap();
    let biz_seqs: Vec<u64> = biz_page2.commits.iter().map(|c| c.commit.seq).collect();
    assert_eq!(biz_seqs, vec![3, 4]);
    assert_eq!(biz_page2.next_cursor.position.commit_seq, 4);
    assert_eq!(biz_page2.next_cursor.position.control_seq, Some(1));
    assert!(!biz_page2.caught_up);

    let ctrl_page = store
        .replay_control_frames(
            &biz_page2.next_cursor,
            10,
            &ReplayPolicy::change_delivery(),
            Some(21),
        )
        .unwrap();
    let ctrl_seqs: Vec<u64> = ctrl_page.frames.iter().map(|f| f.seq).collect();
    assert_eq!(ctrl_seqs, vec![2, 3, 4]);
    assert_eq!(ctrl_page.frames[0].follows, 1);
    assert_eq!(ctrl_page.frames[1].follows, 3);
    assert_eq!(ctrl_page.frames[2].follows, 3);
    assert_eq!(ctrl_page.next_cursor.position.control_seq, Some(4));
    assert!(ctrl_page.caught_up);

    // 3. Interval removed by checkpointing (compaction replaces control.log):
    //    Write control-only frame 5, then compact, then try to replay from (4, 4).
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        txn.control_put(b"jobs/f5", Arc::from(b"v5".as_slice()))
            .unwrap();
        let r = txn.commit().unwrap();
        assert!(!r.committed);
    }
    store.compact().unwrap(); // checkpoints control state and replaces control.log with empty log

    assert!(matches!(
        store.validate_replay_cursor(
            &ctrl_page.next_cursor,
            &ReplayPolicy::change_delivery(),
            Some(21)
        ),
        Err(Error::HistoryGone(_))
    ));
    assert!(matches!(
        store.replay_changes(
            &ctrl_page.next_cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::change_delivery(),
            Some(21)
        ),
        Err(Error::HistoryGone(_))
    ));
    assert!(matches!(
        store.replay_control_frames(
            &ctrl_page.next_cursor,
            10,
            &ReplayPolicy::change_delivery(),
            Some(21)
        ),
        Err(Error::HistoryGone(_))
    ));
}

#[test]
fn nonzero_event_ordinal_is_refused_at_head_and_historical_commit() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
    insert_quad(&store, "ord1");
    insert_quad(&store, "ord2");

    let epoch = store.position_epoch(None);
    // Token round-trip preserves nonzero eventOrdinal for consumers that support it.
    let hist_cursor = ReplayCursor::new(
        ReplayDomain::History,
        RetainedPosition::at_commit(epoch, 1).with_event_ordinal(2),
    );
    let token = hist_cursor.encode_token().unwrap();
    assert_eq!(token.decode().unwrap().position.event_ordinal, 2);

    // Commit-level validation and business replay refuse nonzero eventOrdinal at both a
    // historical commit and at head.
    assert!(matches!(
        store.validate_replay_cursor(&hist_cursor, &ReplayPolicy::history_feed(), None),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        store.replay_changes(
            &hist_cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None
        ),
        Err(Error::Unsupported(_))
    ));

    let head_cursor = ReplayCursor::new(
        ReplayDomain::History,
        RetainedPosition::at_commit(epoch, 2).with_event_ordinal(1),
    );
    assert!(matches!(
        store.validate_replay_cursor(&head_cursor, &ReplayPolicy::history_feed(), None),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        store.replay_changes(
            &head_cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None
        ),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn in_memory_fence_preserves_commit_metadata_across_ring_evictions() {
    let store = Store::in_memory(StoreOptions {
        change_log: false,
        memory_commit_ring: 2,
        ..Default::default()
    });
    insert_quad(&store, "ring1"); // commit 1
    let fence_id = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::Replication,
            "mem:small-ring",
            1,
            None,
            None,
        )
        .unwrap();

    // Write through commit 5 so the 2-slot commit ring evicts commits 1, 2 and 3.
    insert_quad(&store, "ring2");
    insert_quad(&store, "ring3");
    insert_quad(&store, "ring4");
    insert_quad(&store, "ring5");

    let cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(fence_id);
    let mut policy = ReplayPolicy::replication();
    policy.require_exact_state = true;
    policy.require_live_fence = true;

    let page = store
        .replay_changes(&cursor, &ChangesOptions::default(), &policy, None)
        .unwrap();
    let seqs: Vec<u64> = page.commits.iter().map(|c| c.commit.seq).collect();
    assert_eq!(seqs, vec![2, 3, 4, 5]);
    assert!(page.caught_up);

    // Also test promoting already-windowed commits when pinning before ring eviction.
    let store2 = Store::in_memory(StoreOptions {
        change_log: false,
        memory_commit_ring: 3,
        ..Default::default()
    });
    store2
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(10),
            ..Default::default()
        })
        .unwrap();
    insert_quad(&store2, "w1");
    insert_quad(&store2, "w2");
    insert_quad(&store2, "w3");
    let fence2 = uuid::Uuid::new_v4();
    store2
        .pin_replay_fence(
            fence2,
            ReplayDomain::Replication,
            "mem:promote-window",
            1,
            None,
            None,
        )
        .unwrap();
    insert_quad(&store2, "w4");
    insert_quad(&store2, "w5");
    insert_quad(&store2, "w6");

    let cursor2 = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store2.position_epoch(None), 1),
    )
    .with_fence(fence2);
    let page2 = store2
        .replay_changes(&cursor2, &ChangesOptions::default(), &policy, None)
        .unwrap();
    let seqs2: Vec<u64> = page2.commits.iter().map(|c| c.commit.seq).collect();
    assert_eq!(seqs2, vec![2, 3, 4, 5, 6]);
}

#[test]
fn fence_admission_and_advance_verify_full_promised_replay_suffix() {
    // 1. Isolated retained snapshot (gen [0,1] pinned at 0, middle [1,3] gone, current [3,4])
    {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
        store
            .create_snapshot("pin0", &sparkles_core::history::At::Commit(0), None)
            .unwrap();
        insert_quad(&store, "iso1");
        store.compact().unwrap();
        insert_quad(&store, "iso2");
        insert_quad(&store, "iso3");
        store.compact().unwrap();
        insert_quad(&store, "iso4");

        // Commit 1 exists in [0, 1], but commit 2 is gone; pinning 1 must fail closed.
        let id = uuid::Uuid::new_v4();
        assert!(matches!(
            store.pin_replay_fence(id, ReplayDomain::History, "iso:fence", 1, None, None),
            Err(Error::HistoryGone(_))
        ));
        assert!(store.replay_fences().is_empty());
    }

    // 2. Gap inside change-log bounds (log has 1..=5 with commit 3 unrecorded)
    {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
        if let Some(log) = store.change_log() {
            log.set_background(false);
        }
        insert_quad(&store, "g1");
        insert_quad(&store, "g2");
        store
            .set_change_log_settings(ChangeLogSettings {
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        insert_quad(&store, "g3-gap");
        store
            .set_change_log_settings(ChangeLogSettings {
                enabled: Some(true),
                ..Default::default()
            })
            .unwrap();
        insert_quad(&store, "g4");
        insert_quad(&store, "g5");
        store.compact().unwrap();
        store.flush_change_log().unwrap();

        let id = uuid::Uuid::new_v4();
        assert!(matches!(
            store.pin_replay_fence(id, ReplayDomain::Replication, "gap:fence", 1, None, None),
            Err(Error::HistoryGone(_))
        ));
    }

    // 3. Bulk summary inside log bounds refused for strict domain and unreadable advance
    {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: false,
                change_log: true,
                bulk_threshold: 10,
                change_log_bulk_max_quads: 20,
                ..Default::default()
            },
        )
        .unwrap();
        if let Some(log) = store.change_log() {
            log.set_background(false);
        }
        insert_quad(&store, "b1"); // commit 1
        let fence_id = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(
                fence_id,
                ReplayDomain::Replication,
                "adv:strict",
                1,
                None,
                None,
            )
            .unwrap();
        insert_quad(&store, "b2"); // commit 2
        let nt = dir.path().join("bulk_adv.nt");
        let body: String = (0..30)
            .map(|i| format!("<urn:ba:{i:04}> <urn:p> <urn:o:{i:04}> .\n"))
            .collect();
        std::fs::write(&nt, body).unwrap();
        store
            .load(&[sparkles_core::io::Source::from_path(&nt, None).unwrap()])
            .unwrap(); // commit 3 (bulk summary in log)
        insert_quad(&store, "b4"); // commit 4
        store.flush_change_log().unwrap();

        // While fence at 1 holds generations covering 1..=4, advancing to 2 works; now
        // release fence, compact so bulk commit 3 is summary-only in the change log, and
        // verify pinning at 1 or 2 for Replication fails closed!
        store.release_replay_fence(fence_id);
        store.compact().unwrap();
        assert!(matches!(
            store.pin_replay_fence(
                uuid::Uuid::new_v4(),
                ReplayDomain::Replication,
                "sum:strict",
                2,
                None,
                None,
            ),
            Err(Error::HistoryGone(_))
        ));

        // Now pin a History fence at 1 (allowed over summary), then try advancing a
        // Replication fence into an unreadable interval:
        // Create a gap at commit 6 while holding commit 4 via a pin so commit 4..=5
        // exists, then test advancing a fence from 4 into unreadable 5..=6.
        let hist_id = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(hist_id, ReplayDomain::History, "sum:hist", 2, None, None)
            .unwrap();
        assert!(store.release_replay_fence(hist_id));

        // Create a fresh store to test advancing a live fence into an unreadable interval
        // (isolated gen-1 pinned at 1 + gap at 3).
        let dir2 = tempfile::tempdir().unwrap();
        let store2 = Store::open(dir2.path(), persistent_opts(false, true)).unwrap();
        if let Some(log) = store2.change_log() {
            log.set_background(false);
        }
        insert_quad(&store2, "a1");
        let adv_id = uuid::Uuid::new_v4();
        store2
            .pin_replay_fence(
                adv_id,
                ReplayDomain::Replication,
                "adv:unreadable",
                1,
                None,
                None,
            )
            .unwrap();
        insert_quad(&store2, "a2");
        // Disable log (allowed because retained generation gen-1 covers 1..=2!).
        store2
            .set_change_log_settings(ChangeLogSettings {
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        // Advance past head -> NotFound, and verify fence remains at 1.
        assert!(matches!(
            store2.advance_replay_fence(adv_id, 99, None, None),
            Err(Error::NotFound(_))
        ));
        assert_eq!(store2.replay_fences()[0].pinned_commit, 1);
    }
}

#[test]
fn require_live_fence_enforces_domain_commit_floor_and_control_floor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
    store.enable_control().unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Commit 1 + control 1, commit 2 + control 2, commit 3 + control 3
    for i in 1..=3 {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new(format!("urn:fdom:s{i}")).unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new(format!("urn:fdom:o{i}")).unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(format!("jobs/k{i}").as_bytes(), Arc::from(b"ok".as_slice()))
            .unwrap();
        txn.commit().unwrap();
    }

    let hist_fence = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            hist_fence,
            ReplayDomain::History,
            "hist:owner",
            1,
            None,
            None,
        )
        .unwrap();

    // 1. Replication cursor referencing a History fence MUST fail closed.
    let wrong_domain_cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(hist_fence);
    let mut repl_policy = ReplayPolicy::replication();
    repl_policy.require_live_fence = true;
    assert!(matches!(
        store.validate_replay_cursor(&wrong_domain_cursor, &repl_policy, None),
        Err(Error::PreconditionFailed(_))
    ));

    // 2. Stale token after the right fence advanced MUST fail closed even while ordinary
    //    retention still covers commit 1.
    let repl_fence = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            repl_fence,
            ReplayDomain::Replication,
            "repl:owner",
            1,
            None,
            None,
        )
        .unwrap();
    store
        .advance_replay_fence(repl_fence, 3, None, None)
        .unwrap();
    let stale_commit_cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(repl_fence);
    assert!(matches!(
        store.validate_replay_cursor(&stale_commit_cursor, &repl_policy, None),
        Err(Error::PreconditionFailed(_))
    ));

    // 3. Control-tracked fence rejects cursors with older or missing control_seq.
    let cdc_fence = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            cdc_fence,
            ReplayDomain::ChangeDelivery,
            "cdc:owner",
            2,
            Some(2),
            None,
        )
        .unwrap();
    let mut cdc_policy = ReplayPolicy::change_delivery();
    cdc_policy.require_live_fence = true;

    let stale_ctrl = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(7)), 2).with_control_seq(1),
    )
    .with_fence(cdc_fence);
    assert!(matches!(
        store.validate_replay_cursor(&stale_ctrl, &cdc_policy, Some(7)),
        Err(Error::PreconditionFailed(_))
    ));
    let missing_ctrl = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(7)), 2),
    )
    .with_fence(cdc_fence);
    assert!(matches!(
        store.validate_replay_cursor(&missing_ctrl, &cdc_policy, Some(7)),
        Err(Error::PreconditionFailed(_))
    ));

    // Matching domain + floor >= fence floor succeeds.
    let ok_cursor = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(7)), 2).with_control_seq(2),
    )
    .with_fence(cdc_fence);
    assert!(
        store
            .validate_replay_cursor(&ok_cursor, &cdc_policy, Some(7))
            .is_ok()
    );

    // Optional-ID policy preserved: cursor without fence_id still passes when require_live_fence is true.
    let no_fence_cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    );
    assert!(
        store
            .validate_replay_cursor(&no_fence_cursor, &repl_policy, None)
            .is_ok()
    );

    // P2-6 Store-level strict check: change_delivery() refuses None vs None control_epoch.
    let unepoched_cdc = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(None), 3).with_control_seq(3),
    );
    assert!(matches!(
        store.validate_replay_cursor(&unepoched_cdc, &ReplayPolicy::change_delivery(), None),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn opportunistic_expiry_settles_in_memory_replay_holds() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let store = Store::in_memory(StoreOptions {
        change_log: false,
        ..Default::default()
    });
    let now = Arc::new(AtomicI64::new(1_000_000));
    let now_ref = now.clone();
    store.set_clock(Arc::new(move || now_ref.load(Ordering::SeqCst)));

    insert_quad(&store, "oe1");
    let fence_id = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::History,
            "mem:expiring",
            1,
            None,
            Some(10_000),
        )
        .unwrap();
    insert_quad(&store, "oe2");

    // Advance past TTL and trigger expired advance_replay_fence followed by history_tick.
    now.store(1_050_000, Ordering::SeqCst);
    assert!(matches!(
        store.advance_replay_fence(fence_id, 2, None, Some(10_000)),
        Err(Error::PreconditionFailed(_))
    ));
    let _ = store.history_tick().unwrap();

    // Commit 1's in-memory snapshot MUST have been reclaimed (not stuck in replay_held!).
    let cursor = ReplayCursor::new(
        ReplayDomain::History,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    );
    assert!(matches!(
        store.replay_changes(
            &cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None
        ),
        Err(Error::HistoryGone(_))
    ));

    // Also test opportunistic purge inside pin_replay_fence when the new pin is refused.
    let fence2 = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence2,
            ReplayDomain::History,
            "mem:expiring2",
            2,
            None,
            Some(10_000),
        )
        .unwrap();
    insert_quad(&store, "oe3");
    now.store(1_100_000, Ordering::SeqCst);
    assert!(matches!(
        store.pin_replay_fence(
            uuid::Uuid::new_v4(),
            ReplayDomain::History,
            "mem:refused",
            999,
            None,
            None
        ),
        Err(Error::NotFound(_))
    ));
    let cursor2 = ReplayCursor::new(
        ReplayDomain::History,
        RetainedPosition::at_commit(store.position_epoch(None), 2),
    );
    assert!(matches!(
        store.replay_changes(
            &cursor2,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None
        ),
        Err(Error::HistoryGone(_))
    ));
}

#[test]
fn disabling_change_log_refuses_when_live_fence_depends_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
    if let Some(log) = store.change_log() {
        log.set_background(false);
    }

    insert_quad(&store, "cl1");
    insert_quad(&store, "cl2");
    insert_quad(&store, "cl3");
    store.compact().unwrap(); // drops gen-1; commits 1..=2 exist ONLY in the change log
    store.flush_change_log().unwrap();

    let fence_id = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::Replication,
            "log:only-pin",
            1,
            None,
            None,
        )
        .unwrap();

    // Disabling the change log while the log-only fence is live MUST fail with Conflict.
    assert!(matches!(
        store.set_change_log_settings(ChangeLogSettings {
            enabled: Some(false),
            ..Default::default()
        }),
        Err(Error::Conflict(_))
    ));
    assert!(store.change_log_status().unwrap().enabled);

    // Replay from commit 1 via the change log still works.
    let cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(fence_id);
    let mut policy = ReplayPolicy::replication();
    policy.require_live_fence = true;
    let page = store
        .replay_changes(&cursor, &ChangesOptions::default(), &policy, None)
        .unwrap();
    assert_eq!(page.source, Some(ReplaySource::ChangeLog));
    assert_eq!(page.commits.len(), 2);

    // Releasing the fence permits disabling the change log.
    assert!(store.release_replay_fence(fence_id));
    let disabled = store
        .set_change_log_settings(ChangeLogSettings {
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(!disabled.enabled);
}

#[test]
fn bounded_replay_page_scans_only_requested_page_and_honors_cancellation() {
    use std::sync::atomic::AtomicBool;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            group_commit: false,
            change_log: true,
            change_log_segment_bytes: 4096,
            ..Default::default()
        },
    )
    .unwrap();
    let log = store.change_log().unwrap().clone();
    log.set_background(false);

    for i in 1..=80 {
        insert_quad(
            &store,
            &format!("multiseg-commit-{i:04}-payload-0123456789abcdef0123456789abcdef"),
        );
    }
    store.compact().unwrap(); // force replay via change log
    store.flush_change_log().unwrap();

    let status = store.change_log_status().unwrap();
    assert!(
        status.segments >= 3,
        "expected multi-segment change log, got {status:?}"
    );

    let cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    );

    // 1. Already-cancelled call returns Error::Cancelled without scanning any segment.
    let before_cancel = log.unrecorded_segments_inspected();
    let cancelled_opts = ChangesOptions {
        max_commits: 1,
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        store.replay_changes(&cursor, &cancelled_opts, &ReplayPolicy::replication(), None),
        Err(Error::Cancelled)
    ));
    assert_eq!(log.unrecorded_segments_inspected(), before_cancel);

    // 2. A 1-commit page at the beginning inspects only 1 segment and visits O(1) headers.
    let before_page = log.unrecorded_segments_inspected();
    let before_hdrs = log.segment_headers_visited();
    let one_commit = ChangesOptions {
        max_commits: 1,
        ..Default::default()
    };
    let page = store
        .replay_changes(&cursor, &one_commit, &ReplayPolicy::replication(), None)
        .unwrap();
    let inspected = log.unrecorded_segments_inspected() - before_page;
    let hdrs_visited = log.segment_headers_visited() - before_hdrs;
    assert_eq!(page.commits.len(), 1);
    assert_eq!(page.commits[0].commit.seq, 2);
    assert_eq!(
        inspected, 1,
        "1-commit replay page must inspect only 1 segment, not all {} segments",
        status.segments
    );
    assert!(
        hdrs_visited <= 2,
        "1-commit replay page at start should visit <= 2 segment headers, visited {hdrs_visited} of {}",
        status.segments
    );

    // 3. A 1-commit page near the END of a multi-segment log seeks via binary search
    //    instead of linearly walking every preceding segment header.
    let late_cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 78),
    );
    let before_late_seg = log.unrecorded_segments_inspected();
    let before_late_hdr = log.segment_headers_visited();
    let late_page = store
        .replay_changes(
            &late_cursor,
            &one_commit,
            &ReplayPolicy::replication(),
            None,
        )
        .unwrap();
    let late_inspected = log.unrecorded_segments_inspected() - before_late_seg;
    let late_hdrs = log.segment_headers_visited() - before_late_hdr;
    assert_eq!(late_page.commits.len(), 1);
    assert_eq!(late_page.commits[0].commit.seq, 79);
    assert_eq!(
        late_inspected, 1,
        "late 1-commit replay page must inspect only 1 segment, not all {} segments",
        status.segments
    );
    assert!(
        late_hdrs < status.segments as u64 && late_hdrs <= 3,
        "late 1-commit replay page must seek past earlier segments rather than walking all {} headers (visited {late_hdrs})",
        status.segments
    );
}

#[test]
fn strict_replay_distinguishes_quad_budget_from_missing_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, true)).unwrap();
    if let Some(log) = store.change_log() {
        log.set_background(false);
    }

    // Commit 1: 1 quad
    insert_quad(&store, "q1");
    // Commit 2: 3 quads
    {
        let mut txn = store.write_with(CommitKind::Update, Default::default());
        for i in 0..3 {
            let q = Quad::new(
                NamedNode::new(format!("urn:qb:s{i}")).unwrap(),
                NamedNode::new("urn:p").unwrap(),
                NamedNode::new(format!("urn:qb:o{i}")).unwrap(),
                GraphName::DefaultGraph,
            );
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(txn.insert(ids).unwrap());
        }
        txn.commit().unwrap();
    }
    store.flush_change_log().unwrap();

    // Test both RetainedGenerations and ChangeLog paths.
    for use_changelog in [false, true] {
        if use_changelog {
            store.compact().unwrap();
        }
        let cursor0 = ReplayCursor::new(
            ReplayDomain::Replication,
            RetainedPosition::at_commit(store.position_epoch(None), 0),
        );
        let tight = ChangesOptions {
            max_commits: 10,
            max_quads: 1,
            ..Default::default()
        };

        // Must return the exact 1-quad prefix (commit 1), NOT HistoryGone.
        let p1 = store
            .replay_changes(&cursor0, &tight, &ReplayPolicy::replication(), None)
            .unwrap();
        assert_eq!(p1.commits.len(), 1);
        assert_eq!(p1.commits[0].commit.seq, 1);
        assert!(p1.commits[0].complete());
        assert!(!p1.caught_up);
        assert_eq!(p1.next_cursor.position.commit_seq, 1);

        // Next call with max_quads: 1 hits commit 2 (3 quads) as the first commit:
        // must fail with BudgetExceeded, NOT HistoryGone.
        assert!(matches!(
            store.replay_changes(&p1.next_cursor, &tight, &ReplayPolicy::replication(), None),
            Err(Error::BudgetExceeded(_))
        ));

        // Retrying with a larger budget delivers commit 2 in full.
        let roomier = ChangesOptions {
            max_commits: 10,
            max_quads: 10,
            ..Default::default()
        };
        let p2 = store
            .replay_changes(
                &p1.next_cursor,
                &roomier,
                &ReplayPolicy::replication(),
                None,
            )
            .unwrap();
        assert_eq!(p2.commits.len(), 1);
        assert_eq!(p2.commits[0].commit.seq, 2);
        assert!(p2.commits[0].complete());
        assert_eq!(p2.commits[0].added, 3);
        assert!(p2.caught_up);
    }
}

#[test]
fn in_memory_write_without_fences_skips_extra_clock_lock() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let store = Store::in_memory(StoreOptions {
        change_log: false,
        ..Default::default()
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    store.set_clock(Arc::new(move || {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        1_000_000
    }));

    // Without retention windows or replay fences, each write calls the clock once (for
    // the commit timestamp) and remember_past adds zero extra clock calls.
    calls.store(0, Ordering::SeqCst);
    for i in 0..5 {
        insert_quad(&store, &format!("nofence-{i}"));
    }
    let no_fence_calls = calls.load(Ordering::SeqCst);
    assert_eq!(
        no_fence_calls, 5,
        "unsubscribed in-memory writes must not add extra clock acquisitions"
    );

    // Pinning an active fence causes remember_past to consult the clock.
    let fence_id = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::History,
            "clock:fenced",
            store.head_commit().seq,
            None,
            None,
        )
        .unwrap();
    calls.store(0, Ordering::SeqCst);
    for i in 0..5 {
        insert_quad(&store, &format!("fenced-{i}"));
    }
    let fenced_calls = calls.load(Ordering::SeqCst);
    assert!(
        fenced_calls > no_fence_calls,
        "expected fenced writes ({fenced_calls}) to read clock more often than unfenced ({no_fence_calls})"
    );

    // After releasing the fence, writes return to the zero-extra-clock-call fast path.
    assert!(store.release_replay_fence(fence_id));
    calls.store(0, Ordering::SeqCst);
    for i in 0..5 {
        insert_quad(&store, &format!("after-release-{i}"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 5);
}

#[test]
fn in_memory_evicted_ring_commits_use_changelog_or_fail_exact_state() {
    let store = Store::in_memory(StoreOptions {
        change_log: true,
        memory_commit_ring: 2,
        ..Default::default()
    });
    if let Some(log) = store.change_log() {
        log.set_background(false);
    }
    store
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(10),
            ..Default::default()
        })
        .unwrap();

    // Write 4 commits so commits 1 and 2 are evicted from the 2-slot Catalog ring while
    // their snapshots remain in mem_history.window and commits 1..=4 are in the change log.
    insert_quad(&store, "ev1");
    insert_quad(&store, "ev2");
    insert_quad(&store, "ev3");
    insert_quad(&store, "ev4");
    store.flush_change_log().unwrap();

    let fence_id = uuid::Uuid::new_v4();
    store
        .pin_replay_fence(
            fence_id,
            ReplayDomain::Replication,
            "mem:evicted-ring",
            1,
            None,
            None,
        )
        .unwrap();

    let cursor = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 1),
    )
    .with_fence(fence_id);

    // 1. Default replication policy (require_exact_state: false) falls back to ChangeLog
    //    because commit 2 lacks in-memory Catalog metadata.
    let mut log_policy = ReplayPolicy::replication();
    log_policy.require_live_fence = true;
    log_policy.require_exact_state = false;
    assert!(matches!(
        store.validate_replay_cursor(&cursor, &log_policy, None),
        Ok(ResumeDecision::Replay {
            source: ReplaySource::ChangeLog,
            ..
        })
    ));
    let page = store
        .replay_changes(&cursor, &ChangesOptions::default(), &log_policy, None)
        .unwrap();
    assert_eq!(page.source, Some(ReplaySource::ChangeLog));
    let seqs: Vec<u64> = page.commits.iter().map(|c| c.commit.seq).collect();
    // Commits 3..=4 are exact-reconstructable in memory, so ChangeLog stops cleanly at
    // commit 3 and the next page hands off to RetainedGenerations for commit 4.
    assert_eq!(seqs, vec![2, 3]);
    assert!(!page.caught_up);

    let page2 = store
        .replay_changes(
            &page.next_cursor,
            &ChangesOptions::default(),
            &log_policy,
            None,
        )
        .unwrap();
    assert_eq!(page2.source, Some(ReplaySource::RetainedGenerations));
    let seqs2: Vec<u64> = page2.commits.iter().map(|c| c.commit.seq).collect();
    assert_eq!(seqs2, vec![4]);
    assert!(page2.caught_up);

    // 2. Exact-state policy MUST refuse commit 1 -> 2 because commit 2's metadata was
    //    evicted from the in-memory ring (cannot be served from RetainedGenerations).
    let mut exact_policy = ReplayPolicy::replication();
    exact_policy.require_live_fence = true;
    exact_policy.require_exact_state = true;
    assert!(matches!(
        store.validate_replay_cursor(&cursor, &exact_policy, None),
        Err(Error::HistoryGone(_))
    ));
    assert!(matches!(
        store.replay_changes(&cursor, &ChangesOptions::default(), &exact_policy, None),
        Err(Error::HistoryGone(_))
    ));
}

#[test]
fn changelog_summary_does_not_silently_read_generations_and_splits_at_gen_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            group_commit: false,
            change_log: true,
            bulk_threshold: 10,
            change_log_bulk_max_quads: 20,
            ..Default::default()
        },
    )
    .unwrap();
    if let Some(log) = store.change_log() {
        log.set_background(false);
    }

    insert_quad(&store, "pre1"); // commit 1
    insert_quad(&store, "pre2"); // commit 2
    store.compact().unwrap(); // drops gen-1; commits 1..=2 live ONLY in change log, gen-2 is [2, 2]
    store
        .create_snapshot("pin2", &sparkles_core::history::At::Commit(2), None)
        .unwrap();

    // Commit 3: bulk load (> bulk_threshold & > change_log_bulk_max_quads) -> Summary in
    // change log, exact diffable via retained generations [2, 3].
    let nt = dir.path().join("split_bulk.nt");
    let body: String = (0..30)
        .map(|i| format!("<urn:sb:{i:04}> <urn:p> <urn:o:{i:04}> .\n"))
        .collect();
    std::fs::write(&nt, body).unwrap();
    store
        .load(&[sparkles_core::io::Source::from_path(&nt, None).unwrap()])
        .unwrap();
    store.flush_change_log().unwrap();

    // Verify under both history_feed() and replication(): page 1 serves log-only prefix
    // [1, 2] with ChangeLog, and page 2 transitions cleanly to RetainedGenerations for
    // exact commit 3 instead of silently calling diff() inside ChangeLog replay.
    for (domain, policy) in [
        (ReplayDomain::History, ReplayPolicy::history_feed()),
        (ReplayDomain::Replication, ReplayPolicy::replication()),
    ] {
        let cursor0 = ReplayCursor::new(
            domain,
            RetainedPosition::at_commit(store.position_epoch(None), 0),
        );
        let p1 = store
            .replay_changes(&cursor0, &ChangesOptions::default(), &policy, None)
            .unwrap();
        assert_eq!(p1.source, Some(ReplaySource::ChangeLog));
        let seqs1: Vec<u64> = p1.commits.iter().map(|c| c.commit.seq).collect();
        assert_eq!(seqs1, vec![1, 2]);
        assert!(!p1.caught_up);

        let p2 = store
            .replay_changes(&p1.next_cursor, &ChangesOptions::default(), &policy, None)
            .unwrap();
        assert_eq!(p2.source, Some(ReplaySource::RetainedGenerations));
        assert_eq!(p2.commits.len(), 1);
        assert_eq!(p2.commits[0].commit.seq, 3);
        assert!(p2.commits[0].complete());
        assert_eq!(p2.commits[0].added, 30);
        assert!(p2.caught_up);
    }

    // Now drop the snapshot pin and compact so commit 3 is summary-only in the change log.
    store.delete_snapshot("pin2").unwrap();
    store.compact().unwrap();

    let hist_cursor2 = ReplayCursor::new(
        ReplayDomain::History,
        RetainedPosition::at_commit(store.position_epoch(None), 2),
    );
    let summary_page = store
        .replay_changes(
            &hist_cursor2,
            &ChangesOptions::default(),
            &ReplayPolicy::history_feed(),
            None,
        )
        .unwrap();
    assert_eq!(summary_page.source, Some(ReplaySource::ChangeLog));
    assert_eq!(summary_page.commits.len(), 1);
    assert_eq!(summary_page.commits[0].commit.seq, 3);
    assert!(!summary_page.commits[0].complete());
    assert_eq!(summary_page.commits[0].added, 30);

    let repl_cursor2 = ReplayCursor::new(
        ReplayDomain::Replication,
        RetainedPosition::at_commit(store.position_epoch(None), 2),
    );
    assert!(matches!(
        store.replay_changes(
            &repl_cursor2,
            &ChangesOptions::default(),
            &ReplayPolicy::replication(),
            None
        ),
        Err(Error::HistoryGone(_))
    ));
}

#[test]
fn control_replay_is_bounded_and_caught_up_performs_zero_wal_scans() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
    store.enable_control().unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Commits 1..=6 carry WAL-embedded control frames 1..=6.
    for i in 1..=6 {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new(format!("urn:ctrlb:s{i}")).unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new(format!("urn:ctrlb:o{i}")).unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(
            format!("jobs/w{i}").as_bytes(),
            Arc::from(b"wal".as_slice()),
        )
        .unwrap();
        txn.commit().unwrap();
    }
    // Control frames 7..=8 are control-only frames in control.log.
    for i in 7..=8 {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        txn.control_put(
            format!("jobs/l{i}").as_bytes(),
            Arc::from(b"log".as_slice()),
        )
        .unwrap();
        let r = txn.commit().unwrap();
        assert!(!r.committed);
    }

    let policy = ReplayPolicy::change_delivery();

    // 1. Caught-up cursor on both replay_changes and replay_control_frames performs ZERO
    //    WAL scans and ZERO frame materializations.
    let caught_up_cursor = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(1)), 6).with_control_seq(8),
    );
    let stats_before = store.control_scan_stats();
    let biz_page = store
        .replay_changes(
            &caught_up_cursor,
            &ChangesOptions::default(),
            &policy,
            Some(1),
        )
        .unwrap();
    assert!(biz_page.caught_up);
    assert!(biz_page.commits.is_empty());
    let ctrl_page = store
        .replay_control_frames(&caught_up_cursor, 4, &policy, Some(1))
        .unwrap();
    assert!(ctrl_page.caught_up);
    assert!(ctrl_page.frames.is_empty());
    assert_eq!(
        store.control_scan_stats(),
        stats_before,
        "caught-up control replay must not scan WALs or materialize control frames"
    );

    // 2. A 1-frame page over WAL-embedded frames materializes ONLY 1 frame and stops
    //    scanning WAL transactions as soon as frame 2 is found (not scanning commits 3..=6).
    let wal_cursor = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(1)), 6).with_control_seq(1),
    );
    let (wal_before, mat_before) = store.control_scan_stats();
    let wal_page = store
        .replay_control_frames(&wal_cursor, 1, &policy, Some(1))
        .unwrap();
    let (wal_after, mat_after) = store.control_scan_stats();
    assert_eq!(wal_page.frames.len(), 1);
    assert_eq!(wal_page.frames[0].seq, 2);
    assert_eq!(wal_page.next_cursor.position.control_seq, Some(2));
    assert_eq!(
        mat_after - mat_before,
        1,
        "1-frame control page must materialize only 1 frame"
    );
    assert!(
        wal_after - wal_before <= 2,
        "1-frame WAL control page for seq 2 must stop at commit 2 instead of scanning all 6 WAL txns (scanned {})",
        wal_after - wal_before
    );

    // 3. A 1-frame page over control.log materializes ONLY 1 frame and scans ZERO WAL txns.
    let log_cursor = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(1)), 6).with_control_seq(6),
    );
    let (wal_before2, mat_before2) = store.control_scan_stats();
    let log_page = store
        .replay_control_frames(&log_cursor, 1, &policy, Some(1))
        .unwrap();
    let (wal_after2, mat_after2) = store.control_scan_stats();
    assert_eq!(log_page.frames.len(), 1);
    assert_eq!(log_page.frames[0].seq, 7);
    assert_eq!(log_page.next_cursor.position.control_seq, Some(7));
    assert_eq!(mat_after2 - mat_before2, 1);
    assert_eq!(
        wal_after2 - wal_before2,
        0,
        "control.log page must not scan retained WALs"
    );
}

#[test]
fn late_control_page_skips_irrelevant_sealed_generations_and_avoids_quadratic_rescan() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
    store.enable_control().unwrap();
    store
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(50),
            ..Default::default()
        })
        .unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Build 3 sealed generations (gen-1..gen-3) plus live gen-4, each with 4 commits
    // carrying WAL-embedded control frames (frames 1..=16 across commits 1..=16).
    let mut seq = 0u64;
    for g in 0..4 {
        for _ in 0..4 {
            seq += 1;
            let mut txn = store.write_with(CommitKind::Transaction, Default::default());
            txn.set_control(cap).unwrap();
            let q = Quad::new(
                NamedNode::new(format!("urn:sealed:s{seq}")).unwrap(),
                NamedNode::new("urn:p").unwrap(),
                NamedNode::new(format!("urn:sealed:o{seq}")).unwrap(),
                GraphName::DefaultGraph,
            );
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(txn.insert(ids).unwrap());
            txn.control_put(
                format!("jobs/s{seq}").as_bytes(),
                Arc::from(b"ok".as_slice()),
            )
            .unwrap();
            txn.commit().unwrap();
        }
        if g < 3 {
            store.compact().unwrap();
        }
    }
    assert_eq!(store.history().generations.len(), 4);

    let policy = ReplayPolicy::change_delivery();
    let epoch = store.position_epoch(Some(1));

    // 1. Late 1-frame page in live gen-4 (frame 15) must prepare ZERO sealed generations.
    let c14 = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(epoch, 16).with_control_seq(14),
    );
    let gens_before = store.control_gens_prepared();
    let (wal_before, mat_before) = store.control_scan_stats();
    let p15 = store
        .replay_control_frames(&c14, 1, &policy, Some(1))
        .unwrap();
    let gens_after = store.control_gens_prepared();
    let (wal_after, mat_after) = store.control_scan_stats();
    assert_eq!(p15.frames.len(), 1);
    assert_eq!(p15.frames[0].seq, 15);
    assert_eq!(
        gens_after - gens_before,
        0,
        "late 1-frame page in live gen-4 must not prepare any sealed generation"
    );
    assert_eq!(mat_after - mat_before, 1);
    assert!(
        wal_after - wal_before <= 3,
        "expected <= 3 WAL txns in gen-4 to reach frame 15, scanned {}",
        wal_after - wal_before
    );

    // 2. Consecutive 1-frame page in live gen-4 (frame 16) resumes from offset after
    //    frame 15 instead of rescanning from byte 0.
    let gens_b2 = store.control_gens_prepared();
    let (wal_b2, mat_b2) = store.control_scan_stats();
    let p16 = store
        .replay_control_frames(&p15.next_cursor, 1, &policy, Some(1))
        .unwrap();
    let gens_a2 = store.control_gens_prepared();
    let (wal_a2, mat_a2) = store.control_scan_stats();
    assert_eq!(p16.frames.len(), 1);
    assert_eq!(p16.frames[0].seq, 16);
    assert!(p16.caught_up);
    assert_eq!(gens_a2 - gens_b2, 0);
    assert_eq!(mat_a2 - mat_b2, 1);
    assert_eq!(
        wal_a2 - wal_b2,
        1,
        "consecutive 1-frame page must scan only the single next WAL txn"
    );

    // 3. Late 1-frame page in sealed gen-3 (frame 11) prepares ONLY gen-3 (never gen-1 or gen-2).
    let c10 = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(epoch, 16).with_control_seq(10),
    );
    let gens_b3 = store.control_gens_prepared();
    let (wal_b3, mat_b3) = store.control_scan_stats();
    let p11 = store
        .replay_control_frames(&c10, 1, &policy, Some(1))
        .unwrap();
    let gens_a3 = store.control_gens_prepared();
    let (wal_a3, mat_a3) = store.control_scan_stats();
    assert_eq!(p11.frames.len(), 1);
    assert_eq!(p11.frames[0].seq, 11);
    assert_eq!(
        gens_a3 - gens_b3,
        1,
        "1-frame page in sealed gen-3 must prepare only gen-3, not older gen-1/gen-2"
    );
    assert_eq!(mat_a3 - mat_b3, 1);
    assert!(
        wal_a3 - wal_b3 <= 3,
        "expected <= 3 WAL txns in gen-3 to reach frame 11, scanned {}",
        wal_a3 - wal_b3
    );

    // 4. Consecutive 1-frame page in sealed gen-3 (frame 12) reuses the authenticated
    //    index and resumes from offset after frame 11 (0 preparations, 1 WAL txn scanned,
    //    O(1) index entries copied).
    let gens_b4 = store.control_gens_prepared();
    let (wal_b4, mat_b4) = store.control_scan_stats();
    let copies_b4 = store.control_index_entries_copied();
    let p12 = store
        .replay_control_frames(&p11.next_cursor, 1, &policy, Some(1))
        .unwrap();
    let gens_a4 = store.control_gens_prepared();
    let (wal_a4, mat_a4) = store.control_scan_stats();
    let copies_a4 = store.control_index_entries_copied();
    assert_eq!(p12.frames.len(), 1);
    assert_eq!(p12.frames[0].seq, 12);
    assert_eq!(
        gens_a4 - gens_b4,
        0,
        "consecutive 1-frame page in already-authenticated sealed gen-3 must not re-prepare"
    );
    assert_eq!(mat_a4 - mat_b4, 1);
    assert_eq!(
        wal_a4 - wal_b4,
        1,
        "consecutive 1-frame page in sealed gen-3 must scan only 1 WAL txn"
    );
    assert!(
        copies_a4 - copies_b4 <= 2,
        "consecutive 1-frame page must append/slice in place rather than cloning cached Vec (copied {})",
        copies_a4 - copies_b4
    );

    // 5. Full 1-frame-at-a-time catch-up over 20 WAL-embedded control frames in one live
    //    generation must perform O(N) WAL scans AND O(N) index entry copies (not Θ(N²)).
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = Store::open(dir2.path(), persistent_opts(false, false)).unwrap();
    store2.enable_control().unwrap();
    let cap2 = store2.control_writer(ControlOwner::Jobs).unwrap();
    for i in 1..=20 {
        let mut txn = store2.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap2).unwrap();
        let q = Quad::new(
            NamedNode::new(format!("urn:lin:s{i}")).unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new(format!("urn:lin:o{i}")).unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(
            format!("jobs/lin{i}").as_bytes(),
            Arc::from(b"v".as_slice()),
        )
        .unwrap();
        txn.commit().unwrap();
    }
    let mut cur = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store2.position_epoch(Some(1)), 20).with_control_seq(0),
    );
    let (wal_b5, mat_b5) = store2.control_scan_stats();
    let copies_b5 = store2.control_index_entries_copied();
    for expected in 1..=20u64 {
        let page = store2
            .replay_control_frames(&cur, 1, &policy, Some(1))
            .unwrap();
        assert_eq!(page.frames.len(), 1);
        assert_eq!(page.frames[0].seq, expected);
        cur = page.next_cursor;
    }
    let (wal_a5, mat_a5) = store2.control_scan_stats();
    let copies_a5 = store2.control_index_entries_copied();
    assert_eq!(wal_a5 - wal_b5, 20);
    assert_eq!(mat_a5 - mat_b5, 20);
    assert!(
        copies_a5 - copies_b5 <= 40,
        "20 consecutive 1-frame pages must copy O(N) index entries (<= 40), not Θ(N²) (copied {})",
        copies_a5 - copies_b5
    );
}

#[test]
fn early_control_page_skips_newer_business_only_generations_and_live_wal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
    store.enable_control().unwrap();
    store
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(100),
            ..Default::default()
        })
        .unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Commit 1 + control frame 1 in gen-1, then seal gen-1.
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:early:s1").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:early:o1").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/e1", Arc::from(b"ok".as_slice()))
            .unwrap();
        txn.commit().unwrap();
    }
    store.compact().unwrap(); // seals gen-1 [0, 1]

    // Sealed business-only gen-2 (10 commits, no control frames), then live business-only
    // gen-3 (20 commits, no control frames).
    for i in 2..=11 {
        insert_quad(&store, &format!("biz-gen2-{i}"));
    }
    store.compact().unwrap(); // seals gen-2 [1, 11]
    for i in 12..=31 {
        insert_quad(&store, &format!("biz-gen3-{i}"));
    }
    assert_eq!(store.history().generations.len(), 3);

    let policy = ReplayPolicy::change_delivery();
    let c0 = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(1)), 31).with_control_seq(0),
    );
    let gens_before = store.control_gens_prepared();
    let (wal_before, mat_before) = store.control_scan_stats();
    let p1 = store
        .replay_control_frames(&c0, 1, &policy, Some(1))
        .unwrap();
    let gens_after = store.control_gens_prepared();
    let (wal_after, mat_after) = store.control_scan_stats();
    assert_eq!(p1.frames.len(), 1);
    assert_eq!(p1.frames[0].seq, 1);
    assert!(p1.caught_up);
    assert_eq!(
        gens_after - gens_before,
        1,
        "cold early page must prepare only gen-1, not sealed business-only gen-2"
    );
    assert_eq!(
        wal_after - wal_before,
        1,
        "cold early page must scan only commit 1 in gen-1, not the 30 newer business-only commits"
    );
    assert_eq!(mat_after - mat_before, 1);

    // Also verify a cold reopen when a newer control frame (seq 2) exists at the end of
    // live gen-3: a cold early 1-frame page for seq 1 must still probe ascending and touch
    // ONLY gen-1 without preparing gen-2 or scanning gen-3's business-only prefix.
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:early:s32").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:early:o32").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/e2", Arc::from(b"ok".as_slice()))
            .unwrap();
        txn.commit().unwrap();
    }
    drop(store);

    let reopened = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
    let c0_reopen = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(reopened.position_epoch(Some(1)), 32).with_control_seq(0),
    );
    let gens_b2 = reopened.control_gens_prepared();
    let (wal_b2, mat_b2) = reopened.control_scan_stats();
    let p1_reopen = reopened
        .replay_control_frames(&c0_reopen, 1, &policy, Some(1))
        .unwrap();
    let gens_a2 = reopened.control_gens_prepared();
    let (wal_a2, mat_a2) = reopened.control_scan_stats();
    assert_eq!(p1_reopen.frames.len(), 1);
    assert_eq!(p1_reopen.frames[0].seq, 1);
    assert!(!p1_reopen.caught_up);
    assert_eq!(
        gens_a2 - gens_b2,
        1,
        "cold early page after reopen must prepare only gen-1, skipping gen-2"
    );
    assert_eq!(
        wal_a2 - wal_b2,
        1,
        "cold early page after reopen must scan only commit 1, skipping gen-2 and gen-3"
    );
    assert_eq!(mat_a2 - mat_b2, 1);
}

#[test]
fn live_cached_control_index_still_authenticates_after_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
    store.enable_control().unwrap();
    store
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(20),
            ..Default::default()
        })
        .unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Write commit 1 + control frame 1 in live gen-1 and read it so gen-1 is cached while live.
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:auth:s1").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:auth:o1").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/a1", Arc::from(b"v1".as_slice()))
            .unwrap();
        txn.commit().unwrap();
    }
    let policy = ReplayPolicy::change_delivery();
    let epoch = store.position_epoch(Some(1));
    let c0_live = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(epoch, 1).with_control_seq(0),
    );
    let p1 = store
        .replay_control_frames(&c0_live, 1, &policy, Some(1))
        .unwrap();
    assert_eq!(p1.frames.len(), 1);
    assert_eq!(p1.frames[0].seq, 1);

    // Write commit 2 + control frame 2 in gen-1, then compact so gen-1 becomes sealed.
    {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:auth:s2").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:auth:o2").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/a2", Arc::from(b"v2".as_slice()))
            .unwrap();
        txn.commit().unwrap();
    }
    store.compact().unwrap();

    // Corrupt retained gen-0001/commit.json with a mismatching datasetId.
    let commit_json_path = dir.path().join("gen-0001").join("commit.json");
    let orig = std::fs::read_to_string(&commit_json_path).unwrap();
    let old_id = epoch.dataset_id.to_string();
    let bogus_id = uuid::Uuid::new_v4().to_string();
    assert_ne!(old_id, bogus_id);
    assert!(orig.contains(&old_id));
    std::fs::write(&commit_json_path, orig.replace(&old_id, &bogus_id)).unwrap();

    // Requesting frame 2 (unscanned suffix) AND requesting frame 1 (cached while live) must
    // BOTH run sealed-generation authentication and reject the tampered datasetId.
    let c1_sealed = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(epoch, 2).with_control_seq(1),
    );
    assert!(
        matches!(
            store.replay_control_frames(&c1_sealed, 1, &policy, Some(1)),
            Err(Error::Corrupt(_))
        ),
        "sealed gen-0001 with corrupted datasetId must reject frame 2 even after live caching"
    );

    let c0_sealed = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(epoch, 2).with_control_seq(0),
    );
    assert!(
        matches!(
            store.replay_control_frames(&c0_sealed, 1, &policy, Some(1)),
            Err(Error::Corrupt(_))
        ),
        "sealed gen-0001 with corrupted datasetId must reject cached frame 1 until authenticated"
    );

    // 2. Short-WAL case (Round 5 P2 #1): cache a WAL-embedded frame at commit 1 while
    //    live, compact with history retention, and truncate the retained WAL to its
    //    valid 33-byte header before the first sealed read. The bounded proof reaches
    //    only the generation base (0), so `retained_window(Some(1), None)` must NOT
    //    advertise control range `1..=1` from the live cache.
    let dir_short = tempfile::tempdir().unwrap();
    let store_short = Store::open(dir_short.path(), persistent_opts(false, false)).unwrap();
    store_short.enable_control().unwrap();
    store_short
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(20),
            ..Default::default()
        })
        .unwrap();
    let cap_short = store_short.control_writer(ControlOwner::Jobs).unwrap();
    {
        let mut txn = store_short.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap_short).unwrap();
        let q = Quad::new(
            NamedNode::new("urn:short:s1").unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:short:o1").unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.control_put(b"jobs/short1", Arc::from(b"v1".as_slice()))
            .unwrap();
        txn.commit().unwrap();
    }
    let epoch_short = store_short.position_epoch(Some(1));
    let c0_short = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(epoch_short, 1).with_control_seq(0),
    );
    let live_p1 = store_short
        .replay_control_frames(&c0_short, 1, &policy, Some(1))
        .unwrap();
    assert_eq!(live_p1.frames.len(), 1);
    assert_eq!(live_p1.frames[0].seq, 1);

    // Compact to seal gen-0001, then truncate gen-0001/wal.log to its 33-byte valid header.
    store_short.compact().unwrap();
    let wal_path = dir_short.path().join("gen-0001").join("wal.log");
    let wal_bytes = std::fs::read(&wal_path).unwrap();
    assert!(wal_bytes.len() > 33);
    std::fs::write(&wal_path, &wal_bytes[..33]).unwrap();

    let win1 = store_short.retained_window(Some(1), None).unwrap();
    assert_eq!(
        win1.control_retained_range, None,
        "truncated sealed WAL must not advertise cached control range 1..=1"
    );
    // Repeated check must also remain None (no false watermark recorded).
    let win2 = store_short.retained_window(Some(1), None).unwrap();
    assert_eq!(win2.control_retained_range, None);
    // Replay must also fail closed rather than serving stale cached frame 1.
    assert!(matches!(
        store_short.replay_control_frames(&c0_short, 1, &policy, Some(1)),
        Err(Error::HistoryGone(_))
    ));
}

#[test]
fn control_log_distinguishes_middle_record_corruption_from_torn_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), persistent_opts(false, false)).unwrap();
    store.enable_control().unwrap();
    let cap = store.control_writer(ControlOwner::Jobs).unwrap();

    // Write 2 control-only frames into control.log (seq 1 and seq 2).
    for i in 1..=2 {
        let mut txn = store.write_with(CommitKind::Transaction, Default::default());
        txn.set_control(cap).unwrap();
        txn.control_put(
            format!("jobs/m{i}").as_bytes(),
            Arc::from(b"payload".as_slice()),
        )
        .unwrap();
        let r = txn.commit().unwrap();
        assert!(!r.committed);
    }

    let log_path = dir.path().join("control.log");
    let orig_bytes = std::fs::read(&log_path).unwrap();
    let policy = ReplayPolicy::change_delivery();
    let cursor0 = ReplayCursor::new(
        ReplayDomain::ChangeDelivery,
        RetainedPosition::at_commit(store.position_epoch(Some(1)), 0).with_control_seq(0),
    );

    // 1. Corrupt record 1's CRC while record 2 remains intact -> MUST report Error::Corrupt
    //    (not HistoryGone / ControlPruned).
    let mut bad_crc = orig_bytes.clone();
    bad_crc[16 + 4] ^= 0xff;
    std::fs::write(&log_path, &bad_crc).unwrap();
    assert!(
        matches!(
            store.replay_control_frames(&cursor0, 2, &policy, Some(1)),
            Err(Error::Corrupt(_))
        ),
        "corrupted CRC on middle control.log record must return Error::Corrupt"
    );

    // 2. Corrupt record 1's length to run past EOF while record 2 remains intact ->
    //    streaming later_record scan MUST still detect corruption and return Error::Corrupt.
    let mut bad_len = orig_bytes.clone();
    bad_len[16..20].copy_from_slice(&0x00ff_ffffu32.to_le_bytes());
    std::fs::write(&log_path, &bad_len).unwrap();
    assert!(
        matches!(
            store.replay_control_frames(&cursor0, 2, &policy, Some(1)),
            Err(Error::Corrupt(_))
        ),
        "corrupted length on middle control.log record before valid later record must return Error::Corrupt"
    );

    // 3. Append a torn tail (truncated record) after valid records 1 and 2 -> stops
    //    cleanly and delivers both intact frames.
    let mut torn_tail = orig_bytes.clone();
    torn_tail.extend_from_slice(&64u32.to_le_bytes()); // declared 64 bytes
    torn_tail.extend_from_slice(&0xdead_beefu32.to_le_bytes());
    torn_tail.extend_from_slice(&[1, 2, 3, 4]); // truncated payload at EOF
    std::fs::write(&log_path, &torn_tail).unwrap();
    let page = store
        .replay_control_frames(&cursor0, 2, &policy, Some(1))
        .unwrap();
    let seqs: Vec<u64> = page.frames.iter().map(|f| f.seq).collect();
    assert_eq!(seqs, vec![1, 2]);

    // 4. Corrupt the LAST record's CRC with only trailing zeros after it -> torn tail,
    //    delivers intact prefix [1] without reporting Error::Corrupt.
    let rec1_len = u32::from_le_bytes(orig_bytes[16..20].try_into().unwrap()) as usize;
    let rec2_off = 16 + 8 + rec1_len;
    let mut torn_last = orig_bytes.clone();
    torn_last[rec2_off + 4] ^= 0xff;
    torn_last.extend_from_slice(&[0u8; 32]);
    std::fs::write(&log_path, &torn_last).unwrap();
    let page_prefix = store
        .replay_control_frames(&cursor0, 2, &policy, Some(1))
        .unwrap();
    let prefix_seqs: Vec<u64> = page_prefix.frames.iter().map(|f| f.seq).collect();
    assert_eq!(prefix_seqs, vec![1]);
}

#[test]
fn replay_changes_refuses_graph_scoped_evidence_visibility_on_both_sources() {
    use oxrdf::Term;
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    use sparkles_core::evidence::{ClaimKind, ConflictMode, Policy};
    use sparkles_core::managed::{OwnerEntry, OwnerKind};
    use sparkles_core::task::Control;

    const OUTPUT: &str = "urn:ev:accepted";
    const PUBLIC: &str = "urn:public";
    let access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new([OUTPUT, PUBLIC], &[])),
        Graphs::none(),
    ));
    let policy = ReplayPolicy::history_feed();

    for (use_changelog, expected_source) in [
        (false, ReplaySource::RetainedGenerations),
        (true, ReplaySource::ChangeLog),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), persistent_opts(false, use_changelog)).unwrap();
        if let Some(log) = store.change_log() {
            log.set_background(false);
        }

        // Commit 1: public data quad.
        {
            let mut txn = store.write_with(CommitKind::Update, Default::default());
            let q = Quad::new(
                NamedNode::new("urn:pub:s").unwrap(),
                NamedNode::new("urn:p").unwrap(),
                NamedNode::new("urn:pub:o").unwrap(),
                GraphName::NamedNode(NamedNode::new(PUBLIC).unwrap()),
            );
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(txn.insert(ids).unwrap());
            txn.commit().unwrap();
        }

        // Enable Evidence and commit a projection quad in OUTPUT (commit 2).
        let settings = sparkles_core::evidence::Settings {
            enabled: true,
            source_records: vec!["urn:ev:sources".to_string()],
            proposals: vec!["urn:ev:proposals".to_string()],
            decisions: vec!["urn:ev:decisions".to_string()],
            supports: vec!["urn:ev:supports".to_string()],
            projections: vec![OUTPUT.to_string()],
            policies: [(
                "main".to_string(),
                Policy {
                    version: 1,
                    admitted_kinds: vec![ClaimKind::Reported],
                    required_scope: Vec::new(),
                    conflicts: ConflictMode::AdmitLabelled,
                    boundary: vec!["urn:ev:sources".to_string(), "urn:ev:proposals".to_string()],
                    decisions: "urn:ev:decisions".to_string(),
                    supports: "urn:ev:supports".to_string(),
                    output: OUTPUT.to_string(),
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let canonical = settings.canonical(&Control::none()).unwrap();
        let bytes = canonical.bytes().to_vec();
        store
            .enable_managed(
                OwnerKind::Evidence,
                OwnerEntry::for_settings(1, settings.managed_graphs(), &bytes),
                &bytes,
            )
            .unwrap();
        let cap = store
            .managed_writer(OwnerKind::Evidence, uuid::Uuid::new_v4())
            .unwrap();
        {
            let mut txn = store.write();
            txn.set_managed(cap).unwrap();
            let s = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:secret:s")))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:secret:p")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:secret:o")))
                .unwrap();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(OUTPUT)))
                .unwrap();
            txn.insert([s, p, o, g]).unwrap();
            txn.commit().unwrap();
        }

        if use_changelog {
            store.flush_change_log().unwrap();
            store.compact().unwrap();
        }

        let cursor0 = ReplayCursor::new(
            ReplayDomain::History,
            RetainedPosition::at_commit(store.position_epoch(None), 0),
        );
        let unrestricted = store
            .replay_changes(&cursor0, &ChangesOptions::default(), &policy, None)
            .unwrap();
        assert_eq!(unrestricted.source, Some(expected_source));
        assert_eq!(unrestricted.commits.len(), 2);

        let err = store
            .replay_changes(
                &cursor0,
                &ChangesOptions {
                    graphs: Some(access.clone()),
                    ..Default::default()
                },
                &policy,
                None,
            )
            .err();
        assert!(
            matches!(err, Some(Error::NotPermitted(_))),
            "expected NotPermitted on {expected_source:?} replay, got {err:?}"
        );
    }
}
