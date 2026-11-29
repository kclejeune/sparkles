//! Vocabulary governance: the routes, the roles on top of grants, the approval rule,
//! the merge of an approved request, and the file.

use super::*;
use crate::auth::Peer;
use crate::state::{AppState, DbType};
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{Value as J, json};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const G: &str = "urn:g:onto";

struct Srv {
    _dir: tempfile::TempDir,
    st: Arc<AppState>,
    app: Router,
}

fn auth_config() -> String {
    let h = |pw: &str| crate::auth::hash_password_with(pw, 8, 1, 1).unwrap();
    let mut s = String::from("version = 1\n");
    for (name, level, extra) in [
        ("alice", None, "server = [\"server-admin\"]\n"),
        ("ed", Some("write"), ""),
        ("ed2", Some("write"), ""),
        ("rev", Some("read"), ""),
        ("app1", Some("write"), ""),
        ("app2", Some("write"), "roles = [\"stewards\"]\n"),
        ("out", Some("write"), ""),
        ("nobody", None, ""),
    ] {
        s.push_str(&format!(
            "\n[[users]]\nname = \"{name}\"\npassword = \"{}\"\n{extra}",
            h(&format!("{name}-pw"))
        ));
        if let Some(l) = level {
            s.push_str(&format!(
                "\n[[users.grants]]\ndataset = \"ds\"\nlevel = \"{l}\"\n"
            ));
        }
    }
    s.push_str("\n[roles.stewards]\ndatasets = { ds = \"write\" }\n");
    s
}

fn server() -> Srv {
    let dir = tempfile::tempdir().unwrap();
    let mut st = AppState::new(
        &dir.path().join("data"),
        sparkles::store::StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let cfg = dir.path().join("auth.toml");
    std::fs::write(&cfg, auth_config()).unwrap();
    st.auth = Some(Arc::new(
        crate::auth::Auth::open(&cfg, dir.path()).unwrap().0,
    ));
    crate::settings::server::start(&mut st, None, &Default::default()).unwrap();
    let st = Arc::new(st);
    st.create("ds", DbType::Persistent).unwrap();
    st.set_phase(crate::obs::Phase::Ready);
    let store = &st.get("ds").unwrap().store;
    store
        .create_branch("dev", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store.set_branch_protected("main", true).unwrap();
    let app = crate::http::router(st.clone());
    Srv { _dir: dir, st, app }
}

fn basic(user: &str) -> String {
    use base64::Engine;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{user}-pw"))
    )
}

impl Srv {
    async fn send(
        &self,
        method: &str,
        uri: &str,
        user: &str,
        ct: &str,
        body: String,
    ) -> (StatusCode, J) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .extension(ConnectInfo(Peer::Tcp("127.0.0.2:1".parse().unwrap())))
            .header("authorization", basic(user));
        if !body.is_empty() {
            req = req.header("content-type", ct);
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let s = res.status();
        let b = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (s, serde_json::from_slice(&b).unwrap_or(J::Null))
    }

    async fn call(&self, method: &str, uri: &str, user: &str, body: J) -> (StatusCode, J) {
        let b = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        self.send(method, uri, user, "application/json", b).await
    }

    /// Insert a triple of the vocabulary graph on `branch` as `user`.
    async fn edit(&self, user: &str, branch: &str, s: &str) {
        let (code, j) = self
            .send(
                "POST",
                &format!("/ds/update?branch={branch}"),
                user,
                "application/sparql-update",
                format!("INSERT DATA {{ GRAPH <{G}> {{ <{s}> a <http://www.w3.org/2002/07/owl#Class> }} }}"),
            )
            .await;
        assert!(code.is_success(), "{code} {j}");
    }

    fn head(&self, branch: &str) -> u64 {
        self.st
            .get("ds")
            .unwrap()
            .store
            .branch(branch)
            .unwrap()
            .head_commit()
            .seq
    }

    /// Whether `main` holds `<s>` in the vocabulary graph.
    async fn has(&self, s: &str) -> bool {
        let q = format!("ASK {{ GRAPH <{G}> {{ <{s}> ?p ?o }} }}");
        let uri = format!(
            "/ds/query?query={}",
            url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        );
        let (code, j) = self.call("GET", &uri, "alice", J::Null).await;
        assert_eq!(code, StatusCode::OK, "{j}");
        j["boolean"].as_bool().unwrap()
    }

    /// Govern `main` with `approvers` and one required approval.
    async fn govern(&self, approvers: &[&str]) {
        let (code, j) = self
            .call(
                "PUT",
                "/$/vocabularies/ds/onto",
                "alice",
                json!({
                    "title": "Onto",
                    "branch": "main",
                    "graphs": [G],
                    "editors": ["user:ed", "user:ed2"],
                    "reviewers": ["user:rev"],
                    "approvers": approvers,
                }),
            )
            .await;
        assert!(code.is_success(), "{code} {j}");
    }

    async fn open(&self, user: &str) -> String {
        let (code, j) = self
            .call(
                "POST",
                "/$/change-requests/ds",
                user,
                json!({ "vocabulary": "onto", "source": "dev", "title": "Add C", "review": true }),
            )
            .await;
        assert_eq!(code, StatusCode::CREATED, "{j}");
        j["id"].as_str().unwrap().to_string()
    }

    async fn review(
        &self,
        id: &str,
        user: &str,
        verdict: &str,
        head: Option<u64>,
    ) -> (StatusCode, J) {
        let mut b = json!({ "verdict": verdict, "body": "looked at it" });
        if let Some(h) = head {
            b["head"] = h.into();
        }
        self.call(
            "POST",
            &format!("/$/change-requests/ds/{id}/reviews"),
            user,
            b,
        )
        .await
    }

    async fn state(&self, id: &str, user: &str) -> String {
        let (code, j) = self
            .call("GET", &format!("/$/change-requests/ds/{id}"), user, J::Null)
            .await;
        assert_eq!(code, StatusCode::OK, "{j}");
        j["state"].as_str().unwrap().to_string()
    }
}

#[tokio::test]
async fn governing_needs_admin_and_protection_and_refuses_plain_merges() {
    let s = server();
    let body = json!({ "branch": "main", "approvers": ["user:app1"] });
    let (code, _) = s
        .call("PUT", "/$/vocabularies/ds/onto", "ed", body.clone())
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/onto",
            "alice",
            json!({ "branch": "dev" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "branch-not-protected");
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/onto",
            "alice",
            json!({ "branch": "main", "approvers": ["bob"] }),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{j}");
    s.govern(&["user:app1"]).await;
    assert!(
        s.st.get("ds")
            .unwrap()
            .store
            .change_requests("main")
            .unwrap()
    );
    // a second vocabulary on the same branch is refused
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/other",
            "alice",
            json!({ "branch": "main" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    s.edit("ed", "dev", "urn:c").await;
    let (code, j) = s
        .call(
            "POST",
            "/$/merge/ds",
            "app1",
            json!({ "source": "dev", "target": "main" }),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    assert_eq!(j["code"], "change-request-required");
    assert!(!s.has("urn:c").await);
    // the branch keeps its protection while it is governed
    let (code, j) = s
        .call(
            "PATCH",
            "/$/branches/ds/main",
            "alice",
            json!({ "protected": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    let (code, j) = s.call("GET", "/$/vocabularies/ds", "ed", J::Null).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(j["vocabularies"][0]["yourRoles"], json!(["editor"]));
    let (code, _) = s
        .call("GET", "/$/vocabularies/ds/onto", "nobody", J::Null)
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_approved_request_merges_once_at_its_reviewed_head() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    s.edit("ed", "dev", "urn:c").await;
    // roles narrow grants: an outsider with write access cannot open a request
    let (code, j) = s
        .call(
            "POST",
            "/$/change-requests/ds",
            "out",
            json!({ "vocabulary": "onto", "source": "dev", "title": "x" }),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    // a reviewer without write on the source cannot either, even as an editor would
    let id = s.open("ed").await;
    assert_eq!(s.state(&id, "ed").await, "review");
    let head = s.head("dev");
    let (code, j) = s.review(&id, "ed", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    // a reviewer's approval does not count
    let (code, j) = s.review(&id, "rev", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&id, "ed").await, "review");
    // an approval of a head that is not the source's now is refused
    let (code, j) = s.review(&id, "app1", "approve", Some(head - 1)).await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    let (code, j) = s.review(&id, "app1", "approve", None).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{j}");
    let (code, j) = s.review(&id, "app1", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["state"], "approved");
    assert_eq!(j["approvals"]["approvedBy"], json!(["user:app1"]));
    // a later commit on the source dismisses the approval
    s.edit("ed", "dev", "urn:d").await;
    assert_eq!(s.state(&id, "ed").await, "review");
    let merge = format!("/$/change-requests/ds/{id}/merge");
    let (code, j) = s.call("POST", &merge, "app1", J::Null).await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "not-approved");
    let head = s.head("dev");
    s.review(&id, "app1", "approve", Some(head)).await;
    // only an approver merges, and it takes no resolutions
    let (code, _) = s.call("POST", &merge, "ed", J::Null).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, _) = s
        .call("POST", &merge, "app1", json!({ "onConflict": "theirs" }))
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    // a dry run changes nothing
    let (code, j) = s
        .call("POST", &merge, "app1", json!({ "dryRun": true }))
        .await;
    assert!(code.is_success(), "{code} {j}");
    assert!(!s.has("urn:c").await);
    let (code, j) = s
        .call(
            "POST",
            &merge,
            "app2",
            json!({ "message": "Release C and D" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert!(s.has("urn:c").await && s.has("urn:d").await);
    let (_, j) = s
        .call(
            "GET",
            &format!("/$/change-requests/ds/{id}"),
            "rev",
            J::Null,
        )
        .await;
    assert_eq!(j["state"], "merged");
    assert_eq!(j["mergedCommit"], json!(s.head("main")));
    assert!(!j["merging"].as_bool().unwrap());
    let (code, j) = s.call("POST", &merge, "app1", J::Null).await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    let (code, _) = s.review(&id, "app1", "comment", None).await;
    assert_eq!(code, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_request_for_changes_blocks_and_a_role_change_dismisses_approvals() {
    let s = server();
    s.govern(&["user:app1", "role:stewards"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    s.review(&id, "app1", "approve", Some(head)).await;
    assert_eq!(s.state(&id, "ed").await, "approved");
    // app2 holds the approver role through its configured role
    let (code, j) = s.review(&id, "app2", "changes", None).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["state"], "review");
    assert_eq!(j["approvals"]["changesBy"], json!(["user:app2"]));
    // a comment keeps the request for changes
    s.review(&id, "app2", "comment", None).await;
    assert_eq!(s.state(&id, "ed").await, "review");
    s.review(&id, "app2", "approve", Some(head)).await;
    assert_eq!(s.state(&id, "ed").await, "approved");
    // the administrator requires two approvals: the earlier ones no longer count
    let (code, j) = s
        .call(
            "PUT",
            "/$/vocabularies/ds/onto",
            "alice",
            json!({ "approvers": ["user:app1", "role:stewards"], "editors": ["user:ed"], "requiredApprovals": 2 }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["revision"], 2);
    assert_eq!(s.state(&id, "ed").await, "review");
    s.review(&id, "app1", "approve", Some(head)).await;
    assert_eq!(s.state(&id, "ed").await, "review");
    s.review(&id, "app2", "approve", Some(head)).await;
    assert_eq!(s.state(&id, "ed").await, "approved");
}

#[tokio::test]
async fn transitions_belong_to_the_author_and_approvers() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let (code, j) = s
        .call(
            "POST",
            "/$/change-requests/ds",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev", "title": "Draft" }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let id = j["id"].as_str().unwrap().to_string();
    assert_eq!(j["state"], "draft");
    // one open request per source branch
    let (code, _) = s
        .call(
            "POST",
            "/$/change-requests/ds",
            "ed2",
            json!({ "vocabulary": "onto", "source": "dev", "title": "Again" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
    let uri = format!("/$/change-requests/ds/{id}");
    let (code, _) = s.review(&id, "app1", "approve", Some(s.head("dev"))).await;
    assert_eq!(code, StatusCode::CONFLICT, "a draft is not reviewed");
    let (code, _) = s
        .call("PATCH", &uri, "ed2", json!({ "status": "review" }))
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "only the author submits");
    let (code, j) = s
        .call(
            "PATCH",
            &uri,
            "ed",
            json!({ "status": "review", "title": "Add C" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["title"], "Add C");
    let (code, _) = s
        .call("PATCH", &uri, "rev", json!({ "status": "rejected" }))
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, j) = s
        .call("PATCH", &uri, "app1", json!({ "status": "rejected" }))
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["state"], "rejected");
    let (code, _) = s
        .call("PATCH", &uri, "ed", json!({ "status": "review" }))
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
    let (code, _) = s
        .call("PATCH", &uri, "ed", json!({ "status": "merged" }))
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
    let (_, j) = s
        .call(
            "GET",
            "/$/change-requests/ds?state=rejected",
            "rev",
            J::Null,
        )
        .await;
    assert_eq!(j["changeRequests"].as_array().unwrap().len(), 1);
    let (_, j) = s
        .call("GET", "/$/change-requests/ds?state=open", "rev", J::Null)
        .await;
    assert_eq!(j["changeRequests"].as_array().unwrap().len(), 0);
    let (code, _) = s.call("GET", &uri, "nobody", J::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn removing_a_vocabulary_needs_closed_requests_and_reopens_plain_merges() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let (code, j) = s
        .call("DELETE", "/$/vocabularies/ds/onto", "alice", J::Null)
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    s.call(
        "PATCH",
        &format!("/$/change-requests/ds/{id}"),
        "ed",
        json!({ "status": "rejected" }),
    )
    .await;
    let (code, _) = s
        .call("DELETE", "/$/vocabularies/ds/onto", "ed", J::Null)
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, _) = s
        .call("DELETE", "/$/vocabularies/ds/onto", "alice", J::Null)
        .await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert!(
        !s.st
            .get("ds")
            .unwrap()
            .store
            .change_requests("main")
            .unwrap()
    );
    let (code, j) = s
        .call(
            "POST",
            "/$/merge/ds",
            "app1",
            json!({ "source": "dev", "target": "main" }),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
}

#[tokio::test]
async fn a_refused_file_answers_unavailable_and_merges_stay_refused() {
    let s = server();
    s.govern(&["user:app1"]).await;
    let file = s.st.data_dir.join(FILE);
    let mut j: J = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(j["format"], 1);
    j["format"] = 2.into();
    std::fs::write(&file, serde_json::to_vec(&j).unwrap()).unwrap();
    let before = std::fs::read(&file).unwrap();
    let (code, j) = s.call("GET", "/$/vocabularies/ds", "ed", J::Null).await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "governance-unavailable");
    let (code, _) = s
        .call(
            "POST",
            "/$/change-requests/ds",
            "ed",
            json!({ "vocabulary": "onto", "source": "dev", "title": "x" }),
        )
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(std::fs::read(&file).unwrap(), before, "never rewritten");
    s.edit("ed", "dev", "urn:c").await;
    let (code, _) = s
        .call(
            "POST",
            "/$/merge/ds",
            "app1",
            json!({ "source": "dev", "target": "main" }),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_merge_intent_left_by_a_crash_is_reconciled() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    s.review(&id, "app1", "approve", Some(head)).await;
    // the merge commit landed, and the process stopped before the request said so
    let ds = s.st.get("ds").unwrap();
    let dev = ds.store.branch("dev").unwrap();
    let o = sparkles::branch::MergeOptions {
        expect_source: Some(head),
        expect_source_id: Some(dev.branch_id()),
        expect_target_id: Some(ds.store.branch_id()),
        approval: Some(sparkles::branch::MergeApproval {
            request: id.clone(),
        }),
        ..Default::default()
    };
    ds.store.merge("dev", "main", &o).unwrap();
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests[0].merging = Some(Merging {
                head,
                by: "user:app1".into(),
                at: now(),
            });
            Ok(())
        })
        .unwrap();
    let (code, _) = s.review(&id, "rev", "comment", None).await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "the request reads as merged now"
    );
    assert_eq!(s.state(&id, "rev").await, "merged");
    // an intent whose merge did not land is cleared
    s.edit("ed", "dev", "urn:d").await;
    let id2 = s.open("ed").await;
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let r = b.requests.iter_mut().find(|r| r.id == id2).unwrap();
            r.merging = Some(Merging {
                head: 1,
                by: "user:app1".into(),
                at: now(),
            });
            Ok(())
        })
        .unwrap();
    assert_eq!(s.state(&id2, "rev").await, "review");
    let (code, j) = s.review(&id2, "rev", "comment", None).await;
    assert_eq!(code, StatusCode::OK, "{j}");
}

#[test]
fn members_and_ids_are_checked() {
    assert!(valid_member("user:bob") && valid_member("group:x") && valid_member("local"));
    assert!(!valid_member("bob") && !valid_member("user:") && !valid_member("team:x"));
    assert!(valid_id("onto-1.0") && !valid_id("-x") && !valid_id(""));
}
