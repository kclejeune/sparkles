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
            "/$/vocabularies/ds/onto",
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
            "/$/change-requests/ds",
            "devonly",
            json!({ "vocabulary": "onto", "source": "dev", "title": "Rename privacy", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let id = j["id"].as_str().unwrap().to_string();
    let uri = format!("/$/change-requests/ds/{id}");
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
        .call("GET", "/$/change-requests/ds", "devonly", J::Null)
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
        .call("GET", "/$/change-requests/ds", "devonly", J::Null)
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
            "/$/change-requests/ds",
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
            &format!("/$/change-requests/ds/{r2}/merge"),
            "app2",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&r2, "app2").await, "merged");
    let (code, j) = s
        .call(
            "GET",
            &format!("/$/change-requests/ds/{r1}"),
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
            &format!("/$/change-requests/ds/{r1}"),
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
            "/$/change-requests/ds",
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
            &format!("/$/change-requests/ds/{r1}"),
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
            &format!("/$/change-requests/ds/{r1}"),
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
            &format!("/$/change-requests/ds/{r2}/merge"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&r2, "app1").await, "merged");
    let (code, j) = s
        .call(
            "GET",
            &format!("/$/change-requests/ds/{r2}"),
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
            &format!("/$/change-requests/ds/{id}"),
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
            "/$/vocabularies/ds/vrel",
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
            "/$/change-requests/ds",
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
        .call("GET", "/$/change-requests/ds", "app1", J::Null)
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
            &format!("/$/change-requests/ds?after={cursor}"),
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
