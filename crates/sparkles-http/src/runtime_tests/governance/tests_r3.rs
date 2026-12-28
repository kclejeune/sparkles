//! Regression tests for Round 2 review findings on item 627:
//! - Astra r2 P1 #3: deleted branches authorized using their final names (not stale pre-rename names)
//! - Astra r2 P1 #4: merge recovery bound to the request that published the commit
//! - Astra r2 P1 #5 / Neon r2 P3 #1: other requests' byte reservations preserved on terminal updates
//! - Astra r2 P2 #6: head reads pinned to branch incarnation across rename + reuse
//! - Astra r2 P2 #7: listing deadline preserves a progressing cursor when budget expires

use super::*;

/// A branch renamed to a restricted name and then deleted keeps its final name for list,
/// detail, and PATCH authorization; a branch whose final name cannot be established is
/// hidden from branch-scoped callers (Astra r2 P1 #3).
#[tokio::test]
async fn renamed_then_deleted_branch_authorizes_by_final_name() {
    let s = server();
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            json!({
                "branch": "main",
                "editors": ["user:ed", "user:devonly"],
                "reviewers": ["user:rev"],
                "approvers": ["user:app1"],
            }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    s.edit("devonly", "dev", "urn:c").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "devonly",
            json!({ "vocabulary": "onto", "source": "dev", "title": "Rename privacy", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let id = j["id"].as_str().unwrap().to_string();
    let uri = format!("/api/v1/datasets/ds/change-requests/{id}");
    // While named `dev`, `devonly` sees and can edit it.
    let (code, _) = s.call("GET", &uri, "devonly", J::Null).await;
    assert_eq!(code, StatusCode::OK);

    // Rename `dev` -> `secret` (`devonly` has no access to `secret`), then delete `secret`.
    let store = &s.st.get("ds").unwrap().store;
    store.rename_branch("dev", "secret").unwrap();
    let (code, _) = s.call("GET", &uri, "devonly", J::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    store.delete_branch("secret", true).unwrap();

    // After deletion, `devonly` must NOT regain access via the stale creation name `dev`.
    let (code, j) = s.call("GET", &uri, "devonly", J::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{j}");
    let (code, j) = s
        .call(
            "GET",
            "/api/v1/datasets/ds/change-requests",
            "devonly",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert!(
        j["changeRequests"].as_array().unwrap().is_empty(),
        "list exposed renamed+deleted branch to devonly: {j}"
    );
    let (code, j) = s
        .call(
            "PATCH",
            &uri,
            "devonly",
            json!({ "title": "Sneak", "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{j}");

    // A reader on all branches still sees it with its final name `secret`.
    let (code, j) = s.call("GET", &uri, "reader", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["source"], "secret", "{j}");
    assert_eq!(j["sourceGone"], true, "{j}");

    // If a branch UUID cannot be resolved at all (e.g. rollback restore), branch-scoped
    // callers are still denied while a dataset-wide admin (`alice`) can inspect it.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests
                .iter_mut()
                .find(|r| r.id == id)
                .unwrap()
                .source_id = uuid::Uuid::new_v4();
            Ok(())
        })
        .unwrap();
    let (code, j) = s.call("GET", &uri, "devonly", J::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{j}");
    let (code, j) = s
        .call(
            "GET",
            "/api/v1/datasets/ds/change-requests",
            "devonly",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert!(j["changeRequests"].as_array().unwrap().is_empty(), "{j}");
    let (code, j) = s.call("GET", &uri, "alice", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
}

/// An interrupted merge intent for request R1 on `dev` must NOT be marked merged when
/// request R2 on a descendant branch `dev2` merges successfully into `main` (Astra r2 P1 #4).
#[tokio::test]
async fn interrupted_request_is_not_credited_with_descendant_requests_merge() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    s.edit("ed", "dev", "urn:c1").await;
    let r1 = s.open("ed").await;
    let dev1_head = s.head("dev");
    let (code, j) = s.review(&r1, "app1", "approve", Some(dev1_head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");

    // Fork `dev2` from `dev` and add a commit so `dev2` descends from `dev1_head`.
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch(
            "dev2",
            &sparkles::branch::BranchOptions {
                from: "dev".into(),
                ..Default::default()
            },
        )
        .unwrap();
    s.edit("ed", "dev2", "urn:c2").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev2", "title": "R2", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r2 = j["id"].as_str().unwrap().to_string();
    let dev2_head = s.head("dev2");
    let (code, j) = s.review(&r2, "app2", "approve", Some(dev2_head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");

    // Case 1: Plant an interrupted intent on R1 (never committed), then merge R2 via HTTP.
    let main_before = s.head("main");
    let intent = Merging {
        head: dev1_head,
        by: "user:app1".into(),
        at: now(),
        target: Some(main_before),
        baseline: false,
        target_bound: true,
    };
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == r1).unwrap().merging = Some(intent.clone());
            Ok(())
        })
        .unwrap();
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{r2}/merge"),
            "app2",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&r2, "app2").await, "merged");
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "review", "{j}");
    assert_eq!(j["merging"], false, "{j}");
    assert!(
        !j["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "merged"),
        "R1 must not claim R2's merge: {j}"
    );

    // Case 2: Even if R1's intent was planted and R2's commit landed directly in core
    // (before any HTTP reconcile ran on R1), R1 must still NOT claim R2's commit.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == r1).unwrap().merging = Some(intent);
            Ok(())
        })
        .unwrap();
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "review", "{j}");
    assert_eq!(j["merging"], false, "{j}");
    assert!(
        !j["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "merged"),
        "R1 must not claim R2's direct merge record: {j}"
    );
}

/// Near `MAX_FILE_BYTES`, a combined 16 KiB description edit + rejection PATCH on one
/// open request must not consume the byte reservation held for another open request,
/// while a pure rejection of the first and merge settlement of the second still succeed
/// (Astra r2 P1 #5, Neon r2 P3 #1).
#[tokio::test]
async fn combined_edit_and_reject_cannot_steal_another_requests_byte_reserve() {
    let s = server();
    s.govern(&["user:app1"]).await;
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    s.edit("ed", "dev", "urn:c1").await;
    s.edit("ed", "dev2", "urn:c2").await;
    let r1 = s.open("ed").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev2", "title": "R2", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r2 = j["id"].as_str().unwrap().to_string();
    let h2 = s.head("dev2");
    let (code, j) = s.review(&r2, "app1", "approve", Some(h2)).await;
    assert_eq!(code, StatusCode::OK, "{j}");

    // Pad governance.json with closed requests so serialized bytes sit just below the
    // available limit with two open requests (`r1` and `r2`).
    let did = s.st.get("ds").unwrap().store.dataset_id();
    let src_id = uuid::Uuid::new_v4();
    let tgt_id = did;
    let chunk = "x".repeat(MAX_TEXT);
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let reserve = reserve_bytes(b) + 4096;
            let target_len = MAX_FILE_BYTES - reserve - 300;
            let make_pad = |id: String, desc: String| ChangeRequest {
                id,
                vocabulary: "onto".into(),
                dataset: "ds".into(),
                dataset_id: did,
                source: "pad".into(),
                source_id: src_id,
                target: "main".into(),
                target_id: tgt_id,
                title: "Pad".into(),
                description: desc,
                author: "user:ed".into(),
                created: now(),
                updated: now(),
                status: Status::Rejected,
                events: Vec::new(),
                merging: None,
            };
            let base_len = sparkles::formats::settings_to_vec(FILE, b).unwrap().len();
            b.requests
                .push(make_pad("pad-000000".into(), chunk.clone()));
            let one_len = sparkles::formats::settings_to_vec(FILE, b).unwrap().len() - base_len;
            let count = (target_len.saturating_sub(base_len)) / one_len;
            for i in 1..count {
                b.requests
                    .push(make_pad(format!("pad-{i:06}"), chunk.clone()));
            }
            // Fine-tune with one final closed request to sit ~400 bytes below the limit.
            let actual = sparkles::formats::settings_to_vec(FILE, b).unwrap().len();
            let empty_overhead = {
                b.requests.push(make_pad("pad-last".into(), String::new()));
                let with_empty = sparkles::formats::settings_to_vec(FILE, b).unwrap().len();
                b.requests.pop();
                with_empty - actual
            };
            if target_len > actual + empty_overhead + 100 {
                let fill = target_len - actual - empty_overhead;
                b.requests
                    .push(make_pad("pad-last".into(), "y".repeat(fill)));
            }
            Ok(())
        })
        .unwrap();

    // A combined edit + reject sized to fit below MAX_FILE_BYTES only by consuming R2's
    // reserve must be refused rather than eating R2's reserve.
    let cur_len = std::fs::metadata(s.st.data_dir.join(FILE)).unwrap().len() as usize;
    let steal_len = (MAX_FILE_BYTES - cur_len - 400).min(MAX_TEXT);
    assert!(
        steal_len > TERMINAL_RESERVE_PER_OPEN,
        "steal_len={steal_len}"
    );
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "ed",
            json!({ "description": "z".repeat(steal_len), "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "governance-limit", "{j}");

    // Pure rejection of R1 succeeds using R1's own reserve.
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "ed",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "rejected", "{j}");

    // R2's merge admission and settlement still succeed using R2's preserved reserve.
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{r2}/merge"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&r2, "app1").await, "merged");
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r2}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["merging"], false, "{j}");
}

/// After a branch is renamed and its old name is reused by a different incarnation,
/// request status and merge reconciliation still inspect the pinned UUID's head
/// (Astra r2 P2 #6).
#[tokio::test]
async fn head_reads_follow_pinned_incarnation_after_rename_and_reuse() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c1").await;
    let id = s.open("ed").await;
    let orig_head = s.head("dev");
    let (code, j) = s.review(&id, "app1", "approve", Some(orig_head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&id, "app1").await, "approved");

    // Rename `dev` -> `dev-moved` and reuse `dev` with a new branch at a different head.
    let store = &s.st.get("ds").unwrap().store;
    store.rename_branch("dev", "dev-moved").unwrap();
    store
        .create_branch("dev", &sparkles::branch::BranchOptions::default())
        .unwrap();
    s.edit("ed", "dev", "urn:impostor-1").await;
    s.edit("ed", "dev", "urn:impostor-2").await;
    assert_ne!(s.head("dev"), orig_head);

    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["source"], "dev-moved", "{j}");
    assert_eq!(j["sourceHead"], orig_head, "{j}");
    assert_eq!(j["state"], "approved", "{j}");
}

/// When the listing deadline expires while reading a blocked request, `list_requests`
/// returns `partial: true` with a progressing `next` cursor so the next page visits the
/// remaining requests (Astra r2 P2 #7).
#[tokio::test]
async fn list_requests_preserves_progressing_cursor_when_deadline_expires() {
    let s = server();
    s.govern(&["user:app1"]).await;
    let ds = s.st.get("ds").unwrap();
    ds.store
        .create_branch("rel", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds.store
        .create_branch("feat", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds.store.set_branch_protected("rel", true).unwrap();
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/vrel",
            "alice",
            json!({
                "branch": "rel",
                "editors": ["user:ed"],
                "approvers": ["user:app1"],
            }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    // Create the older request on `onto` (`main`), then the newer request on `vrel` (`rel`)
    // so the newest-first scan encounters the blocked `vrel` request first.
    s.edit("ed", "dev", "urn:c1").await;
    let older = s.open("ed").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    s.edit("ed", "feat", "urn:c2").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "vrel", "source": "feat", "title": "Newer blocked", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let newer = j["id"].as_str().unwrap().to_string();

    // Hold `rel`'s writer so the first scanned item (`newer`) exhausts the 2s list budget.
    let ds_hold = Arc::clone(&ds);
    let (tx, rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let rel_store = ds_hold.store.branch("rel").unwrap();
        let _txn = rel_store.write();
        tx.send(()).unwrap();
        let _ = rel_rx.recv();
    });
    rx.recv().unwrap();
    let t0 = std::time::Instant::now();
    let (code, j) = s
        .call(
            "GET",
            "/api/v1/datasets/ds/change-requests",
            "app1",
            J::Null,
        )
        .await;
    let elapsed = t0.elapsed();
    let _ = rel_tx.send(());
    holder.join().unwrap();

    assert_eq!(code, StatusCode::OK, "{j}");
    assert!(
        elapsed < Duration::from_secs(6),
        "list stalled: {elapsed:?}"
    );
    assert_eq!(j["partial"], true, "{j}");
    let cursor = j["next"].as_str().expect("progressing cursor").to_string();
    assert_eq!(cursor, newer, "{j}");
    let page1 = j["changeRequests"].as_array().unwrap();
    assert_eq!(page1.len(), 1, "{j}");
    assert_eq!(page1[0]["id"], newer, "{j}");
    assert_eq!(page1[0]["unreadable"], true, "{j}");

    // Advancing with `?after=<cursor>` returns the second request cleanly.
    let (code, j2) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests?after={cursor}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j2}");
    assert_eq!(j2["partial"], false, "{j2}");
    assert!(j2["next"].is_null(), "{j2}");
    let page2 = j2["changeRequests"].as_array().unwrap();
    assert_eq!(page2.len(), 1, "{j2}");
    assert_eq!(page2[0]["id"], older, "{j2}");
}

/// Parent-version merge intents (`target: Some(t0)` without `targetBound`) must still
/// recover a direct merge that landed after an intervening target commit (`t0 + 2`), and
/// must retain ambiguity (`503`) when two legacy intents compete for the same source head
/// on one release branch (Astra r3 P1 #2).
#[tokio::test]
async fn parent_version_merge_intent_recovers_after_intervening_commit_and_retains_ambiguous_peers()
{
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store
        .create_branch("dev3", &sparkles::branch::BranchOptions::default())
        .unwrap();

    // Part A: parent-shaped intent on R1 (`target: Some(t0)`, `target_bound: false`)
    // where an intervening commit (R2) landed at `t0 + 1` and R1's direct merge landed at
    // `t0 + 2` before the process stopped.
    s.edit("ed", "dev", "urn:r1").await;
    s.edit("ed", "dev2", "urn:r2").await;
    let r1 = s.open("ed").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev2", "title": "R2", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r2 = j["id"].as_str().unwrap().to_string();

    let h1 = s.head("dev");
    let h2 = s.head("dev2");
    let t0 = s.head("main");
    let (code, j) = s.review(&r1, "app1", "approve", Some(h1)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    let (code, j) = s.review(&r2, "app2", "approve", Some(h2)).await;
    assert_eq!(code, StatusCode::OK, "{j}");

    // Land R2 at t0 + 1, then land R1 directly in core at t0 + 2 (simulating parent
    // concurrent merge that committed at t0 + 2 and crashed before updating R1).
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{r2}/merge"),
            "app2",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.head("main"), t0 + 1);

    let ds = s.st.get("ds").unwrap();
    let dev_id = ds.store.branch_id_of("dev").unwrap();
    let main_id = ds.store.branch_id_of("main").unwrap();
    let o = sparkles::branch::MergeOptions {
        expect_source: Some(h1),
        expect_source_id: Some(dev_id),
        expect_target_id: Some(main_id),
        approval: Some(sparkles::branch::MergeApproval {
            request: r1.clone(),
        }),
        ..Default::default()
    };
    ds.store.merge("dev", "main", &o).unwrap();
    assert_eq!(s.head("main"), t0 + 2);

    // Plant an actual parent-shaped format-1 intent (`target: Some(t0)`, no `targetBound`).
    let parent_intent = Merging {
        head: h1,
        by: "user:app1".into(),
        at: now(),
        target: Some(t0),
        baseline: false,
        target_bound: false,
    };
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == r1).unwrap().merging =
                Some(parent_intent.clone());
            Ok(())
        })
        .unwrap();
    // Confirm the persisted JSON has no `targetBound` and format 1 (parent shape).
    let raw: J = serde_json::from_slice(&std::fs::read(s.st.data_dir.join(FILE)).unwrap()).unwrap();
    assert_eq!(raw["format"], 1, "{raw}");

    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(
        j["status"], "merged",
        "parent-shaped intent at t0+2 was discarded: {j}"
    );
    assert_eq!(j["merging"], false, "{j}");
    assert_eq!(j["mergedCommit"], t0 + 2, "{j}");

    // Part B: Two parent-shaped intents on the same release branch targeting the SAME
    // normalized source commit (`dev3@h3` and `dev3b@h3` forked from `dev3`, both with
    // `target: Some(t_base)` and `target_bound: false`). One merge commit lands;
    // reconciling either must retain ambiguity (`503`) rather than assigning the commit
    // to whichever caller reconciles first.
    s.edit("ed", "dev3", "urn:r3").await;
    ds.store
        .create_branch(
            "dev3b",
            &sparkles::branch::BranchOptions {
                from: "dev3".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev3", "title": "R3a", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r3a = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev3b", "title": "R3b", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r3b = j["id"].as_str().unwrap().to_string();

    let h3 = s.head("dev3");
    let t_base = s.head("main");
    let dev3_id = ds.store.branch_id_of("dev3").unwrap();
    let o3 = sparkles::branch::MergeOptions {
        expect_source: Some(h3),
        expect_source_id: Some(dev3_id),
        expect_target_id: Some(main_id),
        approval: Some(sparkles::branch::MergeApproval {
            request: r3a.clone(),
        }),
        ..Default::default()
    };
    ds.store.merge("dev3", "main", &o3).unwrap();
    let legacy_peer = Merging {
        head: h3,
        by: "user:app1".into(),
        at: now(),
        target: Some(t_base),
        baseline: false,
        target_bound: false,
    };
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            for id in [&r3a, &r3b] {
                b.requests.iter_mut().find(|r| r.id == *id).unwrap().merging =
                    Some(legacy_peer.clone());
            }
            Ok(())
        })
        .unwrap();

    // Mutating R3a calls `settle` -> must return 503 and keep both intents intact.
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r3a}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "branch-unreadable", "{j}");
    let body = s.st.governance.read().unwrap();
    for id in [&r3a, &r3b] {
        let req = body.requests.iter().find(|r| r.id == *id).unwrap();
        assert_eq!(req.status, Status::Review, "{id} should stay unresolved");
        assert!(req.merging.is_some(), "{id} intent must remain pending");
    }
}

/// Near `MAX_FILE_BYTES`, admitting a merge must not release return-to-review headroom to
/// unrelated edits while the merge is pending, so settling a refused merge succeeds and
/// never blocks subsequent merges on that release branch (Astra r3 P1 #3).
#[tokio::test]
async fn refused_merge_near_limit_still_settles_after_unrelated_edit_and_unblocks_next_merge() {
    let s = server();
    s.govern(&["user:app1"]).await;
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store
        .create_branch("dev3", &sparkles::branch::BranchOptions::default())
        .unwrap();

    // R1 and R2 target `main`. R1 will fail merge due to a conflict; R2 merges cleanly;
    // R3 is an unrelated open request that will consume any available slack while R1's
    // merge intent is pending.
    s.edit("ed", "dev", "urn:conflict").await;
    s.edit("ed", "dev2", "urn:clean").await;
    s.edit("ed", "dev3", "urn:other").await;
    let r1 = s.open("ed").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev2", "title": "R2", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r2 = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev3", "title": "R3", "review": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r3 = j["id"].as_str().unwrap().to_string();

    let h1 = s.head("dev");
    let h2 = s.head("dev2");
    let (code, j) = s.review(&r1, "app1", "approve", Some(h1)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    let (code, j) = s.review(&r2, "app1", "approve", Some(h2)).await;
    assert_eq!(code, StatusCode::OK, "{j}");

    // Verify `merging_serialized_bytes` matches the exact pretty-printed JSON delta.
    let probe_intent = Merging {
        head: h1,
        by: "user:app1".into(),
        at: now(),
        target: Some(s.head("main")),
        baseline: false,
        target_bound: true,
    };
    {
        let mut b0 = (*s.st.governance.read().unwrap()).clone();
        let len0 = sparkles::formats::settings_to_vec(FILE, &b0).unwrap().len();
        b0.requests.iter_mut().find(|r| r.id == r1).unwrap().merging = Some(probe_intent.clone());
        let len1 = sparkles::formats::settings_to_vec(FILE, &b0).unwrap().len();
        assert_eq!(
            len1 - len0,
            merging_serialized_bytes(&probe_intent),
            "merging_serialized_bytes must match exact JSON delta"
        );
    }

    // Pad governance.json to leave ~300 bytes of ordinary slack above the reserve.
    let did = s.st.get("ds").unwrap().store.dataset_id();
    let src_id = uuid::Uuid::new_v4();
    let chunk = "x".repeat(MAX_TEXT);
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let reserve = reserve_bytes(b) + 4096;
            let target_len = MAX_FILE_BYTES - reserve - 300;
            let make_pad = |id: String, desc: String| ChangeRequest {
                id,
                vocabulary: "onto".into(),
                dataset: "ds".into(),
                dataset_id: did,
                source: "pad".into(),
                source_id: src_id,
                target: "main".into(),
                target_id: did,
                title: "Pad".into(),
                description: desc,
                author: "user:ed".into(),
                created: now(),
                updated: now(),
                status: Status::Rejected,
                events: Vec::new(),
                merging: None,
            };
            let base_len = sparkles::formats::settings_to_vec(FILE, b).unwrap().len();
            b.requests
                .push(make_pad("pad-000000".into(), chunk.clone()));
            let one_len = sparkles::formats::settings_to_vec(FILE, b).unwrap().len() - base_len;
            let count = (target_len.saturating_sub(base_len)) / one_len;
            for i in 1..count {
                b.requests
                    .push(make_pad(format!("pad-{i:06}"), chunk.clone()));
            }
            let actual = sparkles::formats::settings_to_vec(FILE, b).unwrap().len();
            let empty_overhead = {
                b.requests.push(make_pad("pad-last".into(), String::new()));
                let with_empty = sparkles::formats::settings_to_vec(FILE, b).unwrap().len();
                b.requests.pop();
                with_empty - actual
            };
            if target_len > actual + empty_overhead + 100 {
                let fill = target_len - actual - empty_overhead;
                b.requests
                    .push(make_pad("pad-last".into(), "y".repeat(fill)));
            }
            Ok(())
        })
        .unwrap();

    // Plant R1's admitted merge intent (simulating R1's merge currently in flight).
    s.st.governance
        .update_terminal(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == r1).unwrap().merging =
                Some(probe_intent.clone());
            Ok(())
        })
        .unwrap();

    // While R1's merge intent is pending, an unrelated edit on R3 trying to spend the
    // ~1 KiB return-to-review difference must be refused, while a tiny edit within the
    // real slack is accepted.
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r3}"),
            "ed",
            json!({ "description": "a".repeat(700) }),
        )
        .await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "edit stole R1's return-to-review reserve: {j}"
    );
    assert_eq!(j["code"], "governance-limit", "{j}");

    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r3}"),
            "ed",
            json!({ "description": "ok" }),
        )
        .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "small edit within genuine slack failed: {j}"
    );

    // Now R1's merge was refused (never committed), so settling R1 removes its intent and
    // returns it to review — AND R2's subsequent merge on `main` must NOT be wedged!
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{r2}/merge"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "refused R1 wedged subsequent merge of R2: {j}"
    );
    assert_eq!(s.state(&r2, "app1").await, "merged");
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "review", "{j}");
    assert_eq!(j["merging"], false, "{j}");
}

/// A valid parent-version format-1 file with ~1 KiB free below `MAX_FILE_BYTES` for one
/// open request (or ~2 KiB for two open requests) must still settle pure rejections and
/// merges on upgrade while refusing ordinary and combined edit+reject writes that would
/// steal another request's obligation (Astra r3 P2 #4).
#[tokio::test]
async fn upgraded_parent_file_with_one_kib_free_still_settles_rejection_and_merge() {
    let write_parent_file_with_free = |s: &Srv, free_bytes: usize| {
        let did = s.st.get("ds").unwrap().store.dataset_id();
        let src_id = uuid::Uuid::new_v4();
        let chunk = "x".repeat(MAX_TEXT);
        let mut b = (*s.st.governance.read().unwrap()).clone();
        let target_len = MAX_FILE_BYTES - free_bytes;
        let make_pad = |id: String, desc: String| ChangeRequest {
            id,
            vocabulary: "onto".into(),
            dataset: "ds".into(),
            dataset_id: did,
            source: "pad".into(),
            source_id: src_id,
            target: "main".into(),
            target_id: did,
            title: "Pad".into(),
            description: desc,
            author: "user:ed".into(),
            created: now(),
            updated: now(),
            status: Status::Rejected,
            events: Vec::new(),
            merging: None,
        };
        let base_len = sparkles::formats::settings_to_vec(FILE, &b).unwrap().len();
        b.requests
            .push(make_pad("pad-000000".into(), chunk.clone()));
        let one_len = sparkles::formats::settings_to_vec(FILE, &b).unwrap().len() - base_len;
        let count = (target_len.saturating_sub(base_len)) / one_len;
        for i in 1..count {
            b.requests
                .push(make_pad(format!("pad-{i:06}"), chunk.clone()));
        }
        let actual = sparkles::formats::settings_to_vec(FILE, &b).unwrap().len();
        let empty_overhead = {
            b.requests.push(make_pad("pad-last".into(), String::new()));
            let with_empty = sparkles::formats::settings_to_vec(FILE, &b).unwrap().len();
            b.requests.pop();
            with_empty - actual
        };
        if target_len > actual + empty_overhead + 50 {
            let fill = target_len - actual - empty_overhead;
            b.requests
                .push(make_pad("pad-last".into(), "y".repeat(fill)));
        }
        let bytes = sparkles::formats::settings_to_vec(FILE, &b).unwrap();
        assert!(
            bytes.len() <= MAX_FILE_BYTES - free_bytes + 64 && bytes.len() > MAX_FILE_BYTES - 4096,
            "fixture len={} must be accepted by parent (1 KiB/open) yet inside new 4 KiB system reserve",
            bytes.len()
        );
        // Write directly to disk as a parent-version format-1 file and verify format 1.
        let raw: J = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(raw["format"], 1);
        std::fs::write(s.st.data_dir.join(FILE), &bytes).unwrap();
    };

    // Case 1: 1 open request with ~1,024 bytes free (valid parent file) -> pure rejection succeeds,
    // while an ordinary edit is refused.
    let s1 = server();
    s1.govern(&["user:app1"]).await;
    s1.edit("ed", "dev", "urn:p1").await;
    let r1 = s1.open("ed").await;
    write_parent_file_with_free(&s1, 1024);

    let (code, j) = s1
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "ed",
            json!({ "description": "grow" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "governance-limit", "{j}");

    let (code, j) = s1
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r1}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "pure rejection of upgraded parent file failed: {j}"
    );
    assert_eq!(j["status"], "rejected", "{j}");

    // Case 2: 2 open requests with ~2,048 bytes free (valid parent file) -> combined
    // edit+reject on R1 is refused (cannot steal R2's space), pure reject on R1 succeeds,
    // and R2 still merges cleanly.
    let s2 = server();
    s2.govern(&["user:app1"]).await;
    s2.st
        .get("ds")
        .unwrap()
        .store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    s2.edit("ed", "dev", "urn:p2a").await;
    s2.edit("ed", "dev2", "urn:p2b").await;
    let ra = s2.open("ed").await;
    let (code, j) = s2
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev2", "title": "RB", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let rb = j["id"].as_str().unwrap().to_string();
    let hb = s2.head("dev2");
    let (code, j) = s2.review(&rb, "app1", "approve", Some(hb)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    write_parent_file_with_free(&s2, 2048);

    // Combined edit + reject must NOT steal RB's settlement room.
    let (code, j) = s2
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{ra}"),
            "ed",
            json!({ "description": "z".repeat(1600), "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "governance-limit", "{j}");

    // Pure reject of RA succeeds, then merge of RB succeeds too.
    let (code, j) = s2
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{ra}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "rejected", "{j}");

    let (code, j) = s2
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{rb}/merge"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "merge of RB on upgraded parent file failed: {j}"
    );
    assert_eq!(s2.state(&rb, "app1").await, "merged");
}

/// Target-level busy (`409 merge-in-progress`) and recovery (`503 branch-unreadable`)
/// responses must not expose another request's ID to a caller whose source grant excludes
/// that other request's source branch (Astra r3 P2 #9).
#[tokio::test]
async fn target_busy_and_recovery_errors_do_not_disclose_other_requests_id() {
    let s = server();
    let ds = s.st.get("ds").unwrap();
    ds.store
        .create_branch("secret", &sparkles::branch::BranchOptions::default())
        .unwrap();
    // `devonly` has grants on `dev` and `main` only (NOT `secret`).
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            json!({
                "branch": "main",
                "editors": ["user:ed"],
                "approvers": ["user:app1", "user:devonly"],
            }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    s.edit("ed", "secret", "urn:sec1").await;
    ds.store
        .create_branch(
            "secret2",
            &sparkles::branch::BranchOptions {
                from: "secret".into(),
                ..Default::default()
            },
        )
        .unwrap();
    s.edit("ed", "dev", "urn:dev1").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "secret", "title": "Secret A", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_secret_a = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "secret2", "title": "Secret B", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_secret_b = j["id"].as_str().unwrap().to_string();
    let r_dev = s.open("ed").await;

    // Confirm `devonly` cannot see `r_secret_a` or `r_secret_b`.
    let (code, _) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r_secret_a}"),
            "devonly",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    // Approve `r_dev` so `devonly` can merge it.
    let h_dev = s.head("dev");
    let (code, j) = s.review(&r_dev, "devonly", "approve", Some(h_dev)).await;
    assert_eq!(code, StatusCode::OK, "{j}");

    let did = ds.store.dataset_id();
    let main_id = ds.store.branch_id_of("main").unwrap();
    let h_sec = s.head("secret");
    let t_base = s.head("main");

    // Case A: `r_secret_a` is actively merging in this process. Merging `r_dev` must return
    // `409 merge-in-progress` WITHOUT exposing `r_secret_a` in the response.
    s.st.governance
        .update_terminal(|b| -> Result<(), Refusal> {
            b.requests
                .iter_mut()
                .find(|r| r.id == r_secret_a)
                .unwrap()
                .merging = Some(Merging {
                head: h_sec,
                by: "user:app1".into(),
                at: now(),
                target: Some(t_base),
                baseline: false,
                target_bound: true,
            });
            Ok(())
        })
        .unwrap();
    assert!(s.st.governance.start_merge(&r_secret_a, did, main_id));
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{r_dev}/merge"),
            "devonly",
            J::Null,
        )
        .await;
    s.st.governance.end_merge(&r_secret_a);
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "merge-in-progress", "{j}");
    let body_str = j.to_string();
    assert!(
        !body_str.contains(&r_secret_a),
        "409 merge-in-progress leaked unauthorized request ID {r_secret_a}: {body_str}"
    );

    // Case B: `r_secret_a` and `r_secret_b` hold ambiguous legacy intents matching a landed
    // merge on `main`. Merging `r_dev` hits `503 branch-unreadable` while settling target
    // intents and must NOT disclose `r_secret_a` or `r_secret_b`.
    let sec_id = ds.store.branch_id_of("secret").unwrap();
    let o = sparkles::branch::MergeOptions {
        expect_source: Some(h_sec),
        expect_source_id: Some(sec_id),
        expect_target_id: Some(main_id),
        approval: Some(sparkles::branch::MergeApproval {
            request: r_secret_a.clone(),
        }),
        ..Default::default()
    };
    ds.store.merge("secret", "main", &o).unwrap();
    let legacy = Merging {
        head: h_sec,
        by: "user:app1".into(),
        at: now(),
        target: Some(t_base),
        baseline: false,
        target_bound: false,
    };
    s.st.governance
        .update_terminal(|b| -> Result<(), Refusal> {
            for id in [&r_secret_a, &r_secret_b] {
                b.requests.iter_mut().find(|r| r.id == *id).unwrap().merging = Some(legacy.clone());
            }
            Ok(())
        })
        .unwrap();
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{r_dev}/merge"),
            "devonly",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "branch-unreadable", "{j}");
    let body_str = j.to_string();
    assert!(
        !body_str.contains(&r_secret_a) && !body_str.contains(&r_secret_b),
        "503 branch-unreadable leaked unauthorized request ID: {body_str}"
    );
}

/// `governance.json` keeps format 1 for plain bodies, stamps format 2 when carrying
/// `pendingForgets` or slot-bound `targetBound` intents, and refuses newer versions
/// without rewriting the file (Astra r3 P2 #10).
#[tokio::test]
async fn governance_file_versioning_stamps_format_two_for_journal_and_slot_bound_intents() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:v1").await;
    let r1 = s.open("ed").await;
    let path = s.st.data_dir.join(FILE);

    // Plain governance file uses format 1.
    let raw: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw["format"], 1, "{raw}");

    // Adding a slot-bound merge intent stamps format 2; clearing returns to format 1.
    s.st.governance
        .update_terminal(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == r1).unwrap().merging = Some(Merging {
                head: s.head("dev"),
                by: "user:app1".into(),
                at: now(),
                target: Some(s.head("main")),
                baseline: false,
                target_bound: true,
            });
            Ok(())
        })
        .unwrap();
    let raw: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw["format"], 2, "{raw}");

    s.st.governance
        .update_terminal(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == r1).unwrap().merging = None;
            Ok(())
        })
        .unwrap();
    let raw: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw["format"], 1, "{raw}");

    // Adding a `pendingForgets` entry stamps format 2; clearing returns to format 1.
    let did = s.st.get("ds").unwrap().store.dataset_id();
    s.st.governance.record_pending_forget("ds", did).unwrap();
    let raw: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw["format"], 2, "{raw}");
    s.st.governance.clear_pending_forget(did).unwrap();
    let raw: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw["format"], 1, "{raw}");

    // Format 3 (newer release) is refused with 503 governance-unavailable without rewrite.
    let future = br#"{"format":3,"vocabularies":[],"requests":[]}"#;
    std::fs::write(&path, future).unwrap();
    let (code, j) = s
        .call("GET", "/api/v1/datasets/ds/vocabularies", "app1", J::Null)
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "governance-unavailable", "{j}");
    assert_eq!(std::fs::read(&path).unwrap(), future);
}

/// Legacy format-1 recovery must NOT credit a pending request A with a merge commit when
/// a completed peer B on the same normalized source commit and target already recorded a
/// `Merged` event without a commit sequence number (the `a675e3ed` restart-recovery shape),
/// while an unrelated source's legacy intent can still recover its own commit (Astra r4 P1).
#[tokio::test]
async fn legacy_recovery_preserves_ambiguity_against_commitless_historical_peer() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    let ds = s.st.get("ds").unwrap();
    ds.store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds.store
        .create_branch("dev3", &sparkles::branch::BranchOptions::default())
        .unwrap();

    s.edit("ed", "dev", "urn:r4-p1-shared").await;
    s.edit("ed", "dev2", "urn:r4-p1-intervening").await;
    s.edit("ed", "dev3", "urn:r4-p1-unrelated").await;

    // Fork `dev_fork` from `dev` with no new commits so `dev_fork@h1` and `dev@h1` share
    // the exact same normalized source commit despite having different branch IDs.
    ds.store
        .create_branch(
            "dev_fork",
            &sparkles::branch::BranchOptions {
                from: "dev".into(),
                ..Default::default()
            },
        )
        .unwrap();

    let r_b = s.open("ed").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev_fork", "title": "A (same norm source)", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_a = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev2", "title": "Intervening", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_other = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev3", "title": "Unrelated", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_unrelated = j["id"].as_str().unwrap().to_string();

    let h1 = s.head("dev");
    let h2 = s.head("dev2");
    let h3 = s.head("dev3");
    let t0 = s.head("main");
    let dev_id = ds.store.branch_id_of("dev").unwrap();
    let dev2_id = ds.store.branch_id_of("dev2").unwrap();
    let dev3_id = ds.store.branch_id_of("dev3").unwrap();
    let main_id = ds.store.branch_id_of("main").unwrap();

    // Land `dev2` at t0 + 1, `dev` (B's commit) at t0 + 2, and `dev3` at t0 + 3.
    ds.store
        .merge(
            "dev2",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h2),
                expect_source_id: Some(dev2_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: r_other.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(s.head("main"), t0 + 1);
    ds.store
        .merge(
            "dev",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h1),
                expect_source_id: Some(dev_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: r_b.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(s.head("main"), t0 + 2);
    ds.store
        .merge(
            "dev3",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h3),
                expect_source_id: Some(dev3_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: r_unrelated.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(s.head("main"), t0 + 3);

    // Plant format-1 state: B is already `Merged` with `head: Some(h1)` and `commit: None`
    // (the exact `a675e3ed` recovery shape), while A and `r_unrelated` have pending legacy
    // intents from `t0`.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let rb = b.requests.iter_mut().find(|r| r.id == r_b).unwrap();
            rb.status = Status::Merged;
            rb.merging = None;
            let mut ev = Event::new(EventKind::Merged, "user:app2");
            ev.head = Some(h1);
            ev.commit = None;
            ev.body = Some("recorded after a restart: the merge commit is not known".into());
            rb.events.push(ev);

            let ra = b.requests.iter_mut().find(|r| r.id == r_a).unwrap();
            ra.merging = Some(Merging {
                head: h1,
                by: "user:app1".into(),
                at: now(),
                target: Some(t0),
                baseline: false,
                target_bound: false,
            });

            let rc = b.requests.iter_mut().find(|r| r.id == r_unrelated).unwrap();
            rc.merging = Some(Merging {
                head: h3,
                by: "user:app1".into(),
                at: now(),
                target: Some(t0),
                baseline: false,
                target_bound: false,
            });
            Ok(())
        })
        .unwrap();

    // Detail GET on A logs the reconciliation failure and returns 200 with A still pending
    // (must NOT mark A merged or append a second Merged event for t0 + 2).
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r_a}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(
        j["status"], "review",
        "A was falsely credited with commit-less peer B's merge: {j}"
    );
    assert_eq!(j["merging"], true, "{j}");
    assert!(
        !j["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "merged"),
        "A must not append a second merge event for t0 + 2: {j}"
    );

    // Mutation requiring settlement on A returns 503 branch-unreadable and keeps A pending.
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r_a}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "branch-unreadable", "{j}");
    let body = s.st.governance.read().unwrap();
    let ra = body.requests.iter().find(|r| r.id == r_a).unwrap();
    assert_eq!(ra.status, Status::Review);
    assert!(ra.merging.is_some());
    assert!(!ra.events.iter().any(|e| e.kind == EventKind::Merged));
    drop(body);

    // Control: `r_unrelated` on `dev3@h3` (different normalized source commit) is NOT blocked
    // by commit-less peer B (`dev@h1`) and recovers its own commit at `t0 + 3`.
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r_unrelated}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "merged", "{j}");
    assert_eq!(j["mergedCommit"], t0 + 3, "{j}");
}

/// Ordinary request pruning at `MAX_REQUESTS` must preserve closed merged requests whose
/// ownership evidence (both known commit `> t0` and commit-less historical merges) is still
/// needed by outstanding pending merge intents, preventing a second merge event for the
/// same commit after pruning (Astra r4 P1).
#[tokio::test]
async fn pruning_preserves_merge_ownership_evidence_for_pending_legacy_intents() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    let ds = s.st.get("ds").unwrap();
    ds.store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds.store
        .create_branch("dev3", &sparkles::branch::BranchOptions::default())
        .unwrap();

    s.edit("ed", "dev", "urn:prune-1").await;
    s.edit("ed", "dev2", "urn:prune-2").await;
    s.edit("ed", "dev3", "urn:prune-3").await;
    ds.store
        .create_branch(
            "dev_fork",
            &sparkles::branch::BranchOptions {
                from: "dev".into(),
                ..Default::default()
            },
        )
        .unwrap();
    ds.store
        .create_branch(
            "dev3_fork",
            &sparkles::branch::BranchOptions {
                from: "dev3".into(),
                ..Default::default()
            },
        )
        .unwrap();
    ds.store
        .create_branch("dev_trigger1", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds.store
        .create_branch("dev_trigger2", &sparkles::branch::BranchOptions::default())
        .unwrap();

    let r_b = s.open("ed").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev_fork", "title": "A1", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_a1 = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev3", "title": "B2", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_b2 = j["id"].as_str().unwrap().to_string();
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev3_fork", "title": "A2", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let r_a2 = j["id"].as_str().unwrap().to_string();

    let h1 = s.head("dev");
    let h2 = s.head("dev2");
    let h3 = s.head("dev3");
    let t0 = s.head("main");
    let did = ds.store.dataset_id();
    let dev_id = ds.store.branch_id_of("dev").unwrap();
    let dev2_id = ds.store.branch_id_of("dev2").unwrap();
    let dev3_id = ds.store.branch_id_of("dev3").unwrap();
    let main_id = ds.store.branch_id_of("main").unwrap();

    // Land `dev2` at t0 + 1, `dev` at t0 + 2, `dev3` at t0 + 3.
    ds.store
        .merge(
            "dev2",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h2),
                expect_source_id: Some(dev2_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: "intervening".into(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    ds.store
        .merge(
            "dev",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h1),
                expect_source_id: Some(dev_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: r_b.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    ds.store
        .merge(
            "dev3",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h3),
                expect_source_id: Some(dev3_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: r_b2.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();

    // Make `r_b` (commit = Some(t0 + 2)) and `r_b2` (commit = None) the OLDEST closed
    // requests in the file, plant legacy intents on `r_a1` and `r_a2`, and fill the file to
    // `MAX_REQUESTS` with newer closed pads + one older-than-t0 merged request (`r_safe`).
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let rb = b.requests.iter_mut().find(|r| r.id == r_b).unwrap();
            rb.status = Status::Merged;
            rb.updated = "2020-01-01T00:00:00.000Z".into();
            let mut ev = Event::new(EventKind::Merged, "user:app2");
            ev.head = Some(h1);
            ev.commit = Some(t0 + 2);
            rb.events.push(ev);

            let rb2 = b.requests.iter_mut().find(|r| r.id == r_b2).unwrap();
            rb2.status = Status::Merged;
            rb2.updated = "2020-01-01T00:00:01.000Z".into();
            let mut ev2 = Event::new(EventKind::Merged, "user:app2");
            ev2.head = Some(h3);
            ev2.commit = None;
            rb2.events.push(ev2);

            let ra1 = b.requests.iter_mut().find(|r| r.id == r_a1).unwrap();
            ra1.merging = Some(Merging {
                head: h1,
                by: "user:app1".into(),
                at: now(),
                target: Some(t0),
                baseline: false,
                target_bound: false,
            });
            let ra2 = b.requests.iter_mut().find(|r| r.id == r_a2).unwrap();
            ra2.merging = Some(Merging {
                head: h3,
                by: "user:app1".into(),
                at: now(),
                target: Some(t0),
                baseline: false,
                target_bound: false,
            });

            let pad_src = uuid::Uuid::new_v4();
            let mut safe = ChangeRequest {
                id: "safe-before-t0".into(),
                vocabulary: "onto".into(),
                dataset: "ds".into(),
                dataset_id: did,
                source: "p".into(),
                source_id: pad_src,
                target: "main".into(),
                target_id: main_id,
                title: "S".into(),
                description: String::new(),
                author: "user:ed".into(),
                created: "2020-01-01T00:00:02.000Z".into(),
                updated: "2020-01-01T00:00:02.000Z".into(),
                status: Status::Merged,
                events: Vec::new(),
                merging: None,
            };
            let mut ev_safe = Event::new(EventKind::Merged, "user:app1");
            ev_safe.head = Some(1);
            ev_safe.commit = Some(t0);
            safe.events.push(ev_safe);
            b.requests.push(safe);

            let need = MAX_REQUESTS - b.requests.len();
            for i in 0..need {
                b.requests.push(ChangeRequest {
                    id: format!("p{i}"),
                    vocabulary: "o".into(),
                    dataset: "d".into(),
                    dataset_id: did,
                    source: "p".into(),
                    source_id: pad_src,
                    target: "m".into(),
                    target_id: main_id,
                    title: "P".into(),
                    description: String::new(),
                    author: "u".into(),
                    created: "2021-01-01T00:00:00.000Z".into(),
                    updated: format!(
                        "2021-01-01T{:02}:{:02}:{:02}.000Z",
                        i / 3600,
                        (i / 60) % 60,
                        i % 60
                    ),
                    status: Status::Rejected,
                    events: Vec::new(),
                    merging: None,
                });
            }
            assert_eq!(b.requests.len(), MAX_REQUESTS);
            Ok(())
        })
        .unwrap();

    // Open two new requests to trigger ordinary pruning twice.
    for (src, title) in [
        ("dev_trigger1", "Trigger prune 1"),
        ("dev_trigger2", "Trigger prune 2"),
    ] {
        let (code, j) = s
            .call(
                "POST",
                "/api/v1/datasets/ds/change-requests",
                "ed",
                json!({ "vocabulary": "onto", "source": src, "title": title, "review": false }),
            )
            .await;
        assert_eq!(code, StatusCode::CREATED, "{j}");
    }

    // Both `r_b` and `r_b2` survived pruning, while `safe-before-t0` and `p0` were pruned.
    let body = s.st.governance.read().unwrap();
    assert_eq!(body.requests.len(), MAX_REQUESTS);
    assert!(
        body.requests.iter().any(|r| r.id == r_b),
        "pruning dropped merged peer r_b needed by pending intent r_a1"
    );
    assert!(
        body.requests.iter().any(|r| r.id == r_b2),
        "pruning dropped commit-less peer r_b2 needed by pending intent r_a2"
    );
    assert!(!body.requests.iter().any(|r| r.id == "safe-before-t0"));
    assert!(!body.requests.iter().any(|r| r.id == "p0"));
    drop(body);

    // Settling `r_a1` sees `t0 + 2` is still claimed by `r_b` and returns cleanly to review
    // without appending a second Merged event.
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r_a1}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "review", "{j}");
    assert_eq!(j["merging"], false, "{j}");
    assert!(
        !j["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "merged"),
        "r_a1 must not claim r_b's merge commit after pruning: {j}"
    );

    // Settling `r_a2` via PATCH still sees commit-less `r_b2` and refuses with 503 without
    // appending a second Merged event.
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r_a2}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "branch-unreadable", "{j}");
    let body = s.st.governance.read().unwrap();
    let ra2 = body.requests.iter().find(|r| r.id == r_a2).unwrap();
    assert_eq!(ra2.status, Status::Review);
    assert!(ra2.merging.is_some());
    assert!(!ra2.events.iter().any(|e| e.kind == EventKind::Merged));
}

/// Legacy reconciliation with many pending peers on one release branch reads the target
/// merge history once rather than once per pending peer (Astra r4 P2).
#[tokio::test]
async fn legacy_reconciliation_reads_target_history_once_across_many_pending_peers() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    let ds = s.st.get("ds").unwrap();
    ds.store
        .create_branch("dev2", &sparkles::branch::BranchOptions::default())
        .unwrap();
    s.edit("ed", "dev", "urn:p2-main").await;
    s.edit("ed", "dev2", "urn:p2-other").await;
    ds.store
        .create_branch(
            "dev_fork",
            &sparkles::branch::BranchOptions {
                from: "dev".into(),
                ..Default::default()
            },
        )
        .unwrap();

    let r_target = s.open("ed").await;
    let h1 = s.head("dev");
    let h2 = s.head("dev2");
    let t0 = s.head("main");
    let did = ds.store.dataset_id();
    let dev_id = ds.store.branch_id_of("dev").unwrap();
    let dev2_id = ds.store.branch_id_of("dev2").unwrap();
    let dev_fork_id = ds.store.branch_id_of("dev_fork").unwrap();
    let main_id = ds.store.branch_id_of("main").unwrap();

    // Land `dev2` at t0 + 1 and `dev` at t0 + 2.
    ds.store
        .merge(
            "dev2",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h2),
                expect_source_id: Some(dev2_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: "intervening".into(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    ds.store
        .merge(
            "dev",
            "main",
            &sparkles::branch::MergeOptions {
                expect_source: Some(h1),
                expect_source_id: Some(dev_id),
                expect_target_id: Some(main_id),
                approval: Some(sparkles::branch::MergeApproval {
                    request: r_target.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();

    // Plant 40 non-conflicting pending legacy peers on `main` plus `r_target`'s legacy
    // intent (on `dev@h1`, `target: Some(t0)`).
    let peer_count = 40usize;
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let rt = b.requests.iter_mut().find(|r| r.id == r_target).unwrap();
            rt.merging = Some(Merging {
                head: h1,
                by: "user:app1".into(),
                at: now(),
                target: Some(t0),
                baseline: false,
                target_bound: false,
            });
            for i in 0..peer_count {
                b.requests.push(ChangeRequest {
                    id: format!("peer-{i:02}"),
                    vocabulary: "onto".into(),
                    dataset: "ds".into(),
                    dataset_id: did,
                    source: "dev2".into(),
                    source_id: dev2_id,
                    target: "main".into(),
                    target_id: main_id,
                    title: format!("Peer {i}"),
                    description: String::new(),
                    author: "user:ed".into(),
                    created: now(),
                    updated: now(),
                    status: Status::Review,
                    events: Vec::new(),
                    merging: Some(Merging {
                        head: h2,
                        by: "user:app2".into(),
                        at: now(),
                        target: Some(t0),
                        baseline: false,
                        target_bound: false,
                    }),
                });
            }
            Ok(())
        })
        .unwrap();

    // Case 1: With one additional conflicting peer on `dev_fork@h1` (same normalized commit),
    // mutation returns 503 and reads target history ONCE (not 1 + 41 times).
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.push(ChangeRequest {
                id: "peer-conflict".into(),
                vocabulary: "onto".into(),
                dataset: "ds".into(),
                dataset_id: did,
                source: "dev_fork".into(),
                source_id: dev_fork_id,
                target: "main".into(),
                target_id: main_id,
                title: "Conflicting peer".into(),
                description: String::new(),
                author: "user:ed".into(),
                created: now(),
                updated: now(),
                status: Status::Review,
                events: Vec::new(),
                merging: Some(Merging {
                    head: h1,
                    by: "user:app2".into(),
                    at: now(),
                    target: Some(t0),
                    baseline: false,
                    target_bound: false,
                }),
            });
            Ok(())
        })
        .unwrap();
    ds.store.reset_merge_history_reads();
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/api/v1/datasets/ds/change-requests/{r_target}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "branch-unreadable", "{j}");
    assert_eq!(
        ds.store.merge_history_reads(),
        1,
        "reconcile must read target merge history once across {peer_count}+ pending peers"
    );

    // Case 2: Remove the conflicting peer; reconciling `r_target` across the 40 remaining
    // pending peers resolves `t0 + 2` cleanly in a single history read.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.retain(|r| r.id != "peer-conflict");
            Ok(())
        })
        .unwrap();
    ds.store.reset_merge_history_reads();
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{r_target}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["status"], "merged", "{j}");
    assert_eq!(j["mergedCommit"], t0 + 2, "{j}");
    assert_eq!(
        ds.store.merge_history_reads(),
        1,
        "reconcile must read target merge history once when resolving across {peer_count} peers"
    );
}

/// At `MAX_REQUESTS`, a slot-bound or baseline pending intent must NOT block eviction of
/// unrelated historical merge records (such as an oldest commit-less merged row) in favor
/// of a younger rejected row or trigger `409 governance-limit` when only commit-less closed
/// rows exist, while an overlapping legacy intent still protects that row (Astra r5 P2).
#[tokio::test]
async fn pruning_allows_evicting_unrelated_history_for_slot_bound_and_baseline_intents() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    let ds = s.st.get("ds").unwrap();
    for br in ["dev_open1", "dev_open2", "dev_open3", "dev_open4"] {
        ds.store
            .create_branch(br, &sparkles::branch::BranchOptions::default())
            .unwrap();
    }
    s.edit("ed", "dev", "urn:r5-p2").await;
    let h1 = s.head("dev");
    let t0 = s.head("main");
    let did = ds.store.dataset_id();
    let dev_id = ds.store.branch_id_of("dev").unwrap();
    let main_id = ds.store.branch_id_of("main").unwrap();

    let make_row =
        |id: &str, updated: &str, status: Status, merging: Option<Merging>| ChangeRequest {
            id: id.into(),
            vocabulary: "onto".into(),
            dataset: "ds".into(),
            dataset_id: did,
            source: "dev".into(),
            source_id: dev_id,
            target: "main".into(),
            target_id: main_id,
            title: id.into(),
            description: String::new(),
            author: "user:ed".into(),
            created: updated.into(),
            updated: updated.into(),
            status,
            events: Vec::new(),
            merging,
        };
    let make_commitless_merged = |id: &str, updated: &str| {
        let mut r = make_row(id, updated, Status::Merged, None);
        let mut ev = Event::new(EventKind::Merged, "user:app1");
        ev.head = Some(h1);
        ev.commit = None;
        r.events.push(ev);
        r
    };

    // Subcase A: Slot-bound-only intent + oldest commit-less merged row + younger rejected
    // row. Opening a new request on another source must evict the oldest commit-less row
    // and preserve the younger rejected row.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.clear();
            b.requests.push(make_commitless_merged(
                "oldest-commitless",
                "2020-01-01T00:00:00.000Z",
            ));
            b.requests.push(make_row(
                "younger-rejected",
                "2020-01-01T00:00:05.000Z",
                Status::Rejected,
                None,
            ));
            b.requests.push(make_row(
                "pending-slot-bound",
                "2022-01-01T00:00:00.000Z",
                Status::Review,
                Some(Merging {
                    head: h1,
                    by: "user:app1".into(),
                    at: now(),
                    target: Some(t0),
                    baseline: false,
                    target_bound: true,
                }),
            ));
            let fill = MAX_REQUESTS - b.requests.len();
            for i in 0..fill {
                let mut r = make_row(
                    &format!("pad-a-{i}"),
                    "2021-01-01T00:00:00.000Z",
                    Status::Rejected,
                    None,
                );
                r.source_id = uuid::Uuid::new_v4();
                b.requests.push(r);
            }
            assert_eq!(b.requests.len(), MAX_REQUESTS);
            Ok(())
        })
        .unwrap();

    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev_open1", "title": "Slot bound prune", "review": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let body = s.st.governance.read().unwrap();
    assert!(!body.requests.iter().any(|r| r.id == "oldest-commitless"));
    assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));
    drop(body);

    // Subcase B: With ONLY commit-less closed rows on that release + a slot-bound intent,
    // creation succeeds (201) rather than returning 409 governance-limit.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.clear();
            b.requests.push(make_commitless_merged(
                "only-commitless",
                "2020-01-01T00:00:00.000Z",
            ));
            b.requests.push(make_row(
                "pending-slot-bound",
                "2022-01-01T00:00:00.000Z",
                Status::Review,
                Some(Merging {
                    head: h1,
                    by: "user:app1".into(),
                    at: now(),
                    target: Some(t0),
                    baseline: false,
                    target_bound: true,
                }),
            ));
            let fill = MAX_REQUESTS - b.requests.len();
            for i in 0..fill {
                let mut r = make_row(
                    &format!("pad-b-{i}"),
                    "2021-01-01T00:00:00.000Z",
                    Status::Merged,
                    None,
                );
                r.source_id = uuid::Uuid::new_v4();
                b.requests.push(r);
            }
            assert_eq!(b.requests.len(), MAX_REQUESTS);
            Ok(())
        })
        .unwrap();

    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev_open2", "title": "Only commitless", "review": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let body = s.st.governance.read().unwrap();
    assert!(!body.requests.iter().any(|r| r.id == "only-commitless"));
    drop(body);

    // Subcase C: Baseline-only intent allows eviction of the oldest commit-less row and
    // keeps the younger rejected row.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.clear();
            b.requests.push(make_commitless_merged(
                "oldest-commitless",
                "2020-01-01T00:00:00.000Z",
            ));
            b.requests.push(make_row(
                "younger-rejected",
                "2020-01-01T00:00:05.000Z",
                Status::Rejected,
                None,
            ));
            b.requests.push(make_row(
                "pending-baseline",
                "2022-01-01T00:00:00.000Z",
                Status::Review,
                Some(Merging {
                    head: h1,
                    by: "user:app1".into(),
                    at: now(),
                    target: Some(t0),
                    baseline: true,
                    target_bound: false,
                }),
            ));
            let fill = MAX_REQUESTS - b.requests.len();
            for i in 0..fill {
                let mut r = make_row(
                    &format!("pad-c-{i}"),
                    "2021-01-01T00:00:00.000Z",
                    Status::Rejected,
                    None,
                );
                r.source_id = uuid::Uuid::new_v4();
                b.requests.push(r);
            }
            assert_eq!(b.requests.len(), MAX_REQUESTS);
            Ok(())
        })
        .unwrap();

    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev_open3", "title": "Baseline prune", "review": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let body = s.st.governance.read().unwrap();
    assert!(!body.requests.iter().any(|r| r.id == "oldest-commitless"));
    assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));
    drop(body);

    // Subcase D: Overlapping legacy intent still protects the oldest commit-less row and
    // evicts the younger rejected row instead.
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.clear();
            b.requests.push(make_commitless_merged(
                "oldest-commitless",
                "2020-01-01T00:00:00.000Z",
            ));
            b.requests.push(make_row(
                "younger-rejected",
                "2020-01-01T00:00:05.000Z",
                Status::Rejected,
                None,
            ));
            b.requests.push(make_row(
                "pending-legacy",
                "2022-01-01T00:00:00.000Z",
                Status::Review,
                Some(Merging {
                    head: h1,
                    by: "user:app1".into(),
                    at: now(),
                    target: Some(t0),
                    baseline: false,
                    target_bound: false,
                }),
            ));
            let fill = MAX_REQUESTS - b.requests.len();
            for i in 0..fill {
                let mut r = make_row(
                    &format!("pad-d-{i}"),
                    "2021-01-01T00:00:00.000Z",
                    Status::Rejected,
                    None,
                );
                r.source_id = uuid::Uuid::new_v4();
                b.requests.push(r);
            }
            assert_eq!(b.requests.len(), MAX_REQUESTS);
            Ok(())
        })
        .unwrap();

    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev_open4", "title": "Legacy protects", "review": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let body = s.st.governance.read().unwrap();
    assert!(body.requests.iter().any(|r| r.id == "oldest-commitless"));
    assert!(!body.requests.iter().any(|r| r.id == "younger-rejected"));
}
