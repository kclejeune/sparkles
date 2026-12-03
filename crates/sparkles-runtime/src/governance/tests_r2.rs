//! Regression tests of the Round 1 review of item 627: the event and byte reserve, merge
//! recovery from the release branch's history, strict merge bodies, visibility after a
//! branch goes, the binding of requests to their vocabulary, per-field PATCH rules,
//! approvals that rest on their own entry, branch-limited grants, the requirement
//! under overlapping PUT and DELETE, and datasets that cannot keep governance.

use super::*;

/// A request in review on `dev`, approved by `app1` at the head, as `(id, head)`.
async fn approved(s: &Srv) -> (String, u64) {
    s.govern(&["user:app1", "user:app2"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    let (code, j) = s.review(&id, "app1", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    (id, head)
}

/// Pad request `id`'s history with comments, before its last event, to `n` events.
fn pad(s: &Srv, id: &str, n: usize) {
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let r = b.requests.iter_mut().find(|r| r.id == id).unwrap();
            let last = r.events.pop().unwrap();
            while r.events.len() + 1 < n {
                let mut e = Event::new(EventKind::Review, "user:ed");
                e.verdict = Some(Verdict::Comment);
                e.body = Some("again".into());
                r.events.push(e);
            }
            r.events.push(last);
            Ok(())
        })
        .unwrap();
}

/// An intent planted as a crash leaves one, read through serde so it takes every field
/// the format gives a default.
fn plant_intent(s: &Srv, id: &str, head: u64) {
    let m: Merging =
        serde_json::from_value(json!({ "head": head, "by": "user:app1", "at": now() })).unwrap();
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests.iter_mut().find(|r| r.id == id).unwrap().merging = Some(m);
            Ok(())
        })
        .unwrap();
}

/// Merge `dev` into `main` through core with the approval of request `id`, as the
/// change-request route does, without recording it in the request.
fn core_merge(s: &Srv, id: &str, head: u64) {
    let ds = s.st.get("ds").unwrap();
    let dev = ds.store.branch("dev").unwrap();
    let o = sparkles::branch::MergeOptions {
        expect_source: Some(head),
        expect_source_id: Some(dev.branch_id()),
        expect_target_id: Some(ds.store.branch_id()),
        approval: Some(sparkles::branch::MergeApproval {
            request: id.to_string(),
        }),
        ..Default::default()
    };
    ds.store.merge("dev", "main", &o).unwrap();
}

/// A request one event short of the limit refuses more comments, and still merges, is
/// read, and a second one is still rejected: the last slot is kept for the request's
/// one terminal event (Astra 6, Neon P1).
#[tokio::test]
async fn a_full_history_still_merges_rejects_and_reads() {
    let s = server();
    let (id, _) = approved(&s).await;
    pad(&s, &id, MAX_EVENTS - 1);
    let (code, j) = s.review(&id, "rev", "comment", None).await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "governance-limit", "{j}");
    let merge = format!("/$/change-requests/ds/{id}/merge");
    let (code, j) = s.call("POST", &merge, "app1", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&id, "rev").await, "merged");
    // a second request at the limit can still be withdrawn
    s.edit("ed", "dev", "urn:d").await;
    let id2 = s.open("ed").await;
    pad(&s, &id2, MAX_EVENTS - 1);
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/$/change-requests/ds/{id2}"),
            "app1",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&id2, "rev").await, "rejected");
    // nothing can be vocabulary-blocked by a wedged request
    let (code, j) = s
        .call("DELETE", "/$/vocabularies/ds/onto", "alice", J::Null)
        .await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{j}");
}

/// A refused merge of a source the release branch already holds leaves the request in
/// review: "already holds" is not "the merge landed" (Neon P2).
#[tokio::test]
async fn a_refused_merge_of_an_up_to_date_source_stays_in_review() {
    let s = server();
    let (id, _) = approved(&s).await;
    let merge = format!("/$/change-requests/ds/{id}/merge");
    let (code, j) = s.call("POST", &merge, "app1", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    // a second request from the same, already merged source
    let id2 = s.open("ed").await;
    let head = s.head("dev");
    let (code, j) = s.review(&id2, "app1", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    let main = s.head("main");
    let (code, j) = s
        .call(
            "POST",
            &format!("/$/change-requests/ds/{id2}/merge"),
            "app1",
            json!({ "expect": { "target": main + 100 } }),
        )
        .await;
    assert!(code.is_client_error(), "{code} {j}");
    let (code, j) = s
        .call(
            "GET",
            &format!("/$/change-requests/ds/{id2}"),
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
        "{j}"
    );
}

/// A merge that landed before a crash is recovered from the release branch's history
/// when the source moved on or is gone before the next read (Astra 4).
#[tokio::test]
async fn a_merge_is_recovered_after_the_source_moves_or_goes() {
    let s = server();
    let (id, head) = approved(&s).await;
    core_merge(&s, &id, head);
    plant_intent(&s, &id, head);
    // the source moves on before anyone reads the request
    s.edit("ed", "dev", "urn:later").await;
    assert_eq!(s.state(&id, "app1").await, "merged");

    // and again with the source deleted
    s.edit("ed", "dev", "urn:e").await;
    let id2 = s.open("ed").await;
    let head2 = s.head("dev");
    let (code, j) = s.review(&id2, "app1", "approve", Some(head2)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    core_merge(&s, &id2, head2);
    plant_intent(&s, &id2, head2);
    s.st.get("ds")
        .unwrap()
        .store
        .delete_branch("dev", true)
        .unwrap();
    let (code, j) = s
        .call(
            "GET",
            &format!("/$/change-requests/ds/{id2}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["state"], "merged", "{j}");
}

/// A `dryRun` that is not a boolean is refused before anything merges, on the
/// change-request route and on the plain merge route (Astra 7).
#[tokio::test]
async fn a_malformed_dry_run_never_merges() {
    let s = server();
    let (id, _) = approved(&s).await;
    let main = s.head("main");
    let (code, j) = s
        .call(
            "POST",
            &format!("/$/change-requests/ds/{id}/merge"),
            "app1",
            json!({ "dryRun": "yes" }),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{j}");
    assert_eq!(s.head("main"), main);
    assert_eq!(s.state(&id, "app1").await, "approved");
    // the plain route into an ungoverned branch
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch("side", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let side = s.head("side");
    let (code, j) = s
        .call(
            "POST",
            "/$/merge/ds",
            "alice",
            json!({ "source": "dev", "target": "side", "dryRun": 1 }),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{j}");
    assert_eq!(s.head("side"), side);
}

/// A request stays private to the readers of both of its branches after its source is
/// deleted: the stored name decides (Astra 5).
#[tokio::test]
async fn history_stays_private_after_the_source_goes() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let uri = format!("/$/change-requests/ds/{id}");
    let (code, _) = s.call("GET", &uri, "mainr", J::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    s.st.get("ds")
        .unwrap()
        .store
        .delete_branch("dev", true)
        .unwrap();
    let (code, j) = s.call("GET", &uri, "mainr", J::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{j}");
    let (code, j) = s
        .call("GET", "/$/change-requests/ds", "mainr", J::Null)
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["changeRequests"].as_array().unwrap().len(), 0, "{j}");
    // a reader of every branch still sees it
    let (code, j) = s.call("GET", &uri, "reader", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
}

/// A closed request keeps its vocabulary's binding: a vocabulary of the same id made
/// again on another branch is another vocabulary (Astra 3).
#[tokio::test]
async fn requests_bind_their_vocabulary() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let (code, j) = s
        .call(
            "PATCH",
            &format!("/$/change-requests/ds/{id}"),
            "ed",
            json!({ "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    let (code, _) = s
        .call("DELETE", "/$/vocabularies/ds/onto", "alice", J::Null)
        .await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch("rel", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store.set_branch_protected("rel", true).unwrap();
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/onto",
            "alice",
            json!({ "branch": "rel", "editors": ["user:ed"], "approvers": ["user:app1"] }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    let (code, j) = s
        .call("GET", &format!("/$/change-requests/ds/{id}"), "ed", J::Null)
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["yourRoles"], json!([]), "{j}");
}

/// Each PATCH field needs its own grant and role, a no-op from someone without either
/// writes nothing, and concurrent edits of different fields both stay (Astra 8, 16).
#[tokio::test]
async fn patch_fields_are_authorized_one_by_one() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let uri = format!("/$/change-requests/ds/{id}");
    let (code, j) = s.call("PATCH", &uri, "reader", json!({})).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    let (code, j) = s
        .call("PATCH", &uri, "out", json!({ "status": "review" }))
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    for i in 0..12 {
        let t = format!("title {i}");
        let d = format!("description {i}");
        let (a, b) = tokio::join!(
            s.call("PATCH", &uri, "ed", json!({ "title": t })),
            s.call("PATCH", &uri, "ed", json!({ "description": d }))
        );
        assert_eq!(a.0, StatusCode::OK, "{a:?}");
        assert_eq!(b.0, StatusCode::OK, "{b:?}");
        let (_, j) = s.call("GET", &uri, "ed", J::Null).await;
        assert_eq!(j["title"], t, "{j}");
        assert_eq!(j["description"], d, "{j}");
    }
}

/// An approval through a `group:` or `role:` entry holds only while the approver is a
/// member of that entry, not of another listed one (Astra 9).
#[tokio::test]
async fn an_approval_rests_on_its_own_entry() {
    let s = server();
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/onto",
            "alice",
            json!({
                "branch": "main",
                "editors": ["user:ed"],
                "approvers": ["role:stewards", "group:ops"],
            }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    let b = s.st.governance.read().unwrap();
    let v = &b.vocabularies[0];
    for caller in ["app1", "app2"] {
        let p = s.principal(caller);
        let verifier = Verifier {
            caller: &p,
            auth: s.st.auth.as_deref(),
        };
        // app2 is a steward, not a member of ops
        assert!(verifier.holds_now(v, "user:app2", "role:stewards"));
        assert!(
            !verifier.holds_now(v, "user:app2", "group:ops"),
            "as {caller}"
        );
    }
}

/// A caller whose grants cover a release branch and its source, but not `main`, uses
/// the governance routes (Astra 10).
#[tokio::test]
async fn a_release_writer_without_main_uses_the_routes() {
    let s = server();
    let store = &s.st.get("ds").unwrap().store;
    for b in ["rel", "feat"] {
        store
            .create_branch(b, &sparkles::branch::BranchOptions::default())
            .unwrap();
    }
    store.set_branch_protected("rel", true).unwrap();
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/onto",
            "alice",
            json!({ "branch": "rel", "editors": ["user:relw"], "approvers": ["user:app1"] }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    let (code, j) = s.call("GET", "/$/vocabularies/ds", "relw", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["vocabularies"].as_array().unwrap().len(), 1, "{j}");
    let (code, j) = s
        .call(
            "POST",
            "/$/change-requests/ds",
            "relw",
            json!({ "vocabulary": "onto", "source": "feat", "title": "Feat" }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let (code, j) = s
        .call("GET", "/$/change-requests/ds", "relw", J::Null)
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["changeRequests"].as_array().unwrap().len(), 1, "{j}");
}

/// Overlapping PUT and DELETE of vocabularies on one branch leave the requirement set
/// exactly while a vocabulary governs the branch (Astra 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_requirement_follows_overlapping_put_and_delete() {
    let s = server();
    let ds = s.st.get("ds").unwrap();
    let store = &ds.store;
    store
        .create_branch("rel", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store.set_branch_protected("rel", true).unwrap();
    let s_ref = &s;
    let put = |id: &str| {
        let uri = format!("/$/vocabularies/ds/{id}");
        async move {
            s_ref
                .call(
                    "PUT",
                    &uri,
                    "alice",
                    json!({ "branch": "rel", "approvers": ["user:app1"] }),
                )
                .await
        }
    };
    for round in 0..20 {
        let (code, j) = put("a").await;
        assert!(code.is_success(), "{code} {j}");
        let (_, _) = tokio::join!(
            s.call("DELETE", "/$/vocabularies/ds/a", "alice", J::Null),
            put("b")
        );
        let governed =
            s.st.governance
                .read()
                .unwrap()
                .vocabularies
                .iter()
                .any(|v| v.branch == "rel");
        assert_eq!(
            store.change_requests("rel").unwrap(),
            governed,
            "round {round}"
        );
        for id in ["a", "b"] {
            s.call(
                "DELETE",
                &format!("/$/vocabularies/ds/{id}"),
                "alice",
                J::Null,
            )
            .await;
        }
        assert!(!store.change_requests("rel").unwrap(), "round {round}");
    }
}

/// A dataset that does not outlive the process is not governed on a server that keeps
/// its governance file (Astra 18).
#[tokio::test]
async fn an_in_memory_dataset_is_not_governed() {
    let s = server();
    let ds = s.st.create("mem", DbType::Memory).unwrap();
    ds.store.set_branch_protected("main", true).unwrap();
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/mem/onto",
            "alice",
            json!({ "branch": "main", "approvers": ["user:app1"] }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "governance-needs-persistence", "{j}");
    assert!(!ds.store.change_requests("main").unwrap());
}

/// Enforcing governance restores protection and the change-request requirement on a
/// governed branch whose branch table was rebuilt with the same dataset identity (Astra 2).
#[tokio::test]
async fn a_kept_identity_restore_keeps_main_governed() {
    let s = server();
    s.govern(&["user:app1"]).await;
    let ds = s.st.get("ds").unwrap();
    ds.store
        .set_change_requests("main", false, None, &Default::default())
        .unwrap();
    ds.store.set_branch_protected("main", false).unwrap();
    assert!(!ds.store.branch_info("main").unwrap().protected);
    assert!(!ds.store.change_requests("main").unwrap());
    enforce(&s.st, &ds).unwrap();
    assert!(ds.store.branch_info("main").unwrap().protected);
    assert!(ds.store.change_requests("main").unwrap());
}

/// A dry-run change-request merge returns the write preview with its merge report nested
/// under `merge`, matching `MergePreview` in OpenAPI, without modifying target or state
/// (Astra 17).
#[tokio::test]
async fn dry_run_merge_returns_preview_with_nested_merge_report() {
    let s = server();
    let (id, _) = approved(&s).await;
    let main_before = s.head("main");
    let (code, j) = s
        .call(
            "POST",
            &format!("/$/change-requests/ds/{id}/merge"),
            "app1",
            json!({ "dryRun": true }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["dryRun"], true, "{j}");
    assert_eq!(j["committed"], false, "{j}");
    assert_eq!(j["wouldCommit"], true, "{j}");
    assert!(j["merge"].is_object(), "{j}");
    assert_eq!(j["merge"]["merged"], false, "{j}");
    assert_eq!(j["merge"]["upToDate"], false, "{j}");
    assert_eq!(s.head("main"), main_before);
    assert_eq!(s.state(&id, "app1").await, "approved");

    // `dryRun: null` is accepted as `false` and performs the real merge (`MergeResult`).
    let (code, j) = s
        .call(
            "POST",
            &format!("/$/change-requests/ds/{id}/merge"),
            "app1",
            json!({ "dryRun": null }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["merged"], true, "{j}");
    assert_eq!(s.state(&id, "app1").await, "merged");

    // An already-up-to-date dry run returns the top-level `MergeResult` (`upToDate: true`)
    // without a nested `merge` wrapper (Astra r2 P3 #12).
    let id2 = s.open("ed").await;
    let head = s.head("dev");
    let (code, j) = s.review(&id2, "app1", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    let (code, j) = s
        .call(
            "POST",
            &format!("/$/change-requests/ds/{id2}/merge"),
            "app1",
            json!({ "dryRun": true }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["upToDate"], true, "{j}");
    assert!(
        j.get("merge").is_none(),
        "up-to-date dry run returns MergeResult: {j}"
    );
    assert_eq!(s.state(&id2, "app1").await, "approved");
}

/// A PATCH that combines a rejection with a title edit requires source write access for
/// the title edit even when the caller also has release write access as an approver
/// (Astra 8).
#[tokio::test]
async fn combined_patch_checks_each_field_independently() {
    let s = server();
    let store = &s.st.get("ds").unwrap().store;
    store
        .create_branch("rel", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store
        .create_branch("feat", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store.set_branch_protected("rel", true).unwrap();
    // `relw` has write on `rel` and `feat`, not `main`. Govern `rel` with `relw` as
    // editor and approver, open from `feat` by `ed`? Even simpler: govern `main` with
    // `relw`? No, govern `rel` with `ed` as author, then check `ed` vs `relw`.
    // Govern `rel` with `app1` (writes all) vs `relw` (writes `rel` and `feat` only):
    // Open CR on `main` from `feat`? Wait: `mainr` only reads `main`.
    // Use a request authored by `relw` from `dev` -> `rel`? `relw` cannot write `dev`, so
    // `ed` opens? No, let `ed` open from `dev` -> `main`, then verify `app1` (approver,
    // not author) cannot edit title even while rejecting.
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let uri = format!("/$/change-requests/ds/{id}");
    let (code, j) = s
        .call(
            "PATCH",
            &uri,
            "app1",
            json!({ "title": "Hijack", "status": "rejected" }),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    assert_eq!(s.state(&id, "app1").await, "review");
}

/// A list call with a tight writer lock on a branch bounds the head lookup and marks
/// the blocked request `unreadable` with `sourceHead: null` (Astra 11, 12).
#[tokio::test]
async fn unreadable_release_branch_marks_request_unreadable() {
    let s = server();
    let (id, _) = approved(&s).await;
    assert_eq!(s.state(&id, "app1").await, "approved");
    // Corrupt/break a non-main release branch so opening it fails while its table name stays.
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
    assert!(code.is_success(), "{code} {j}");
    s.edit("ed", "feat", "urn:r").await;
    let (code, j) = s
        .call(
            "POST",
            "/$/change-requests/ds",
            "ed",
            json!({ "vocabulary": "vrel", "source": "feat", "title": "Rel CR", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let rid = j["id"].as_str().unwrap().to_string();
    let feat_head = s.head("feat");
    let (code, j) = s.review(&rid, "app1", "approve", Some(feat_head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&rid, "app1").await, "approved");
    // Hold `rel`'s writer lock on a background thread so `list` hits its deadline on
    // `head_commit_until` and marks the request unreadable without stalling.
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
            "/$/change-requests/ds?vocabulary=vrel",
            "app1",
            J::Null,
        )
        .await;
    let elapsed = t0.elapsed();
    let _ = rel_tx.send(());
    holder.join().unwrap();
    assert_eq!(code, StatusCode::OK, "{j}");
    assert!(
        elapsed < std::time::Duration::from_secs(6),
        "list stalled for {elapsed:?}"
    );
    let rows = j["changeRequests"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{j}");
    assert_eq!(rows[0]["unreadable"], true, "{j}");
    assert!(rows[0]["sourceHead"].is_null(), "{j}");
    assert_eq!(rows[0]["state"], "review", "{j}");
}
