//! Vocabulary governance: the routes, the roles on top of grants, the approval rule,
//! the merge of an approved request, and the file.

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{Value as J, json};
use sparkles_runtime::auth::Peer;
use sparkles_runtime::auth::Principal;
use sparkles_runtime::governance::*;
use sparkles_runtime::state::{AppState, DbType};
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
    let h = |pw: &str| sparkles_runtime::auth::hash_password_with(pw, 8, 1, 1).unwrap();
    let mut s = String::from("version = 1\n");
    for (name, level, extra) in [
        ("alice", None, "server = [\"server-admin\"]\n"),
        ("ed", Some("write"), ""),
        ("ed2", Some("write"), ""),
        ("rev", Some("write"), ""),
        ("reader", Some("read"), ""),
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
    // grants limited to some branches: `relw` writes `rel` and `feat` but not `main`,
    // `mainr` reads `main` only, `devonly` writes `dev` and reads `main` (not `secret`)
    for (name, level, branches) in [
        ("relw", "write", "[\"rel\", \"feat\"]"),
        ("mainr", "read", "[\"main\"]"),
        ("devonly", "write", "[\"dev\", \"main\"]"),
    ] {
        s.push_str(&format!(
            "\n[[users]]\nname = \"{name}\"\npassword = \"{}\"\n\n[[users.grants]]\ndataset = \"ds\"\nlevel = \"{level}\"\nbranches = {branches}\n",
            h(&format!("{name}-pw"))
        ));
    }
    s.push_str(&format!(
        r#"
[[users]]
name = "cloner"
password = "{}"
datasets = {{ copy = "admin" }}
[[users.grants]]
dataset = "ds"
level = "admin"
branches = ["main"]
"#,
        h("cloner-pw")
    ));
    s.push_str("\n[roles.stewards]\ndatasets = { ds = \"write\" }\n");
    s
}

fn server() -> Srv {
    server_with_kind(DbType::Persistent)
}

fn server_with_kind(kind: DbType) -> Srv {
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
        sparkles_runtime::auth::Auth::open(&cfg, dir.path())
            .unwrap()
            .0,
    ));
    sparkles_runtime::settings::server::start(&mut st, None, &Default::default()).unwrap();
    let st = Arc::new(st);
    st.create("ds", kind).unwrap();
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    let store = &st.get("ds").unwrap().store;
    store
        .create_branch("dev", &sparkles::branch::BranchOptions::default())
        .unwrap();
    store.set_branch_protected("main", true).unwrap();
    let app = crate::router(st.clone());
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
            .header(
                "authorization",
                if user.starts_with("Bearer ") {
                    user.to_string()
                } else {
                    basic(user)
                },
            );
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
                "/api/v1/datasets/ds/vocabularies/onto",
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
                "/api/v1/datasets/ds/change-requests",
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
            &format!("/api/v1/datasets/ds/change-requests/{id}/reviews"),
            user,
            b,
        )
        .await
    }

    async fn state(&self, id: &str, user: &str) -> String {
        let (code, j) = self
            .call(
                "GET",
                &format!("/api/v1/datasets/ds/change-requests/{id}"),
                user,
                J::Null,
            )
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
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
            "ed",
            body.clone(),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            json!({ "branch": "dev" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "branch-not-protected");
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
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
            "/api/v1/datasets/ds/vocabularies/other",
            "alice",
            json!({ "branch": "main" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    s.edit("ed", "dev", "urn:c").await;
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge",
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
            "/api/v1/datasets/ds/branches/main",
            "alice",
            json!({ "protected": false }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    let (code, j) = s
        .call("GET", "/api/v1/datasets/ds/vocabularies", "ed", J::Null)
        .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(j["vocabularies"][0]["yourRoles"], json!(["editor"]));
    let (code, _) = s
        .call(
            "GET",
            "/api/v1/datasets/ds/vocabularies/onto",
            "nobody",
            J::Null,
        )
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
            "/api/v1/datasets/ds/change-requests",
            "out",
            json!({ "vocabulary": "onto", "source": "dev", "title": "x" }),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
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
    let merge = format!("/api/v1/datasets/ds/change-requests/{id}/merge");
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
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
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
            "/api/v1/datasets/ds/vocabularies/onto",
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
            "/api/v1/datasets/ds/change-requests",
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
            "/api/v1/datasets/ds/change-requests",
            "ed2",
            json!({ "vocabulary": "onto", "source": "dev", "title": "Again" }),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
    let uri = format!("/api/v1/datasets/ds/change-requests/{id}");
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
            "/api/v1/datasets/ds/change-requests?state=rejected",
            "rev",
            J::Null,
        )
        .await;
    assert_eq!(j["changeRequests"].as_array().unwrap().len(), 1);
    let (_, j) = s
        .call(
            "GET",
            "/api/v1/datasets/ds/change-requests?state=open",
            "rev",
            J::Null,
        )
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
        .call(
            "DELETE",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    s.call(
        "PATCH",
        &format!("/api/v1/datasets/ds/change-requests/{id}"),
        "ed",
        json!({ "status": "rejected" }),
    )
    .await;
    let (code, _) = s
        .call(
            "DELETE",
            "/api/v1/datasets/ds/vocabularies/onto",
            "ed",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, _) = s
        .call(
            "DELETE",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            J::Null,
        )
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
            "/api/v1/datasets/ds/merge",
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
    j["format"] = 3.into();
    std::fs::write(&file, serde_json::to_vec(&j).unwrap()).unwrap();
    let before = std::fs::read(&file).unwrap();
    let (code, j) = s
        .call("GET", "/api/v1/datasets/ds/vocabularies", "ed", J::Null)
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{j}");
    assert_eq!(j["code"], "governance-unavailable");
    let (code, _) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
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
            "/api/v1/datasets/ds/merge",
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
                target: None,
                baseline: false,
                target_bound: false,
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
    let head2 = s.head("dev");
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            let r = b.requests.iter_mut().find(|r| r.id == id2).unwrap();
            r.merging = Some(Merging {
                head: head2,
                by: "user:app1".into(),
                at: now(),
                target: None,
                baseline: false,
                target_bound: false,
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

impl Srv {
    /// A token minted by `user` with `datasets` as its scope, as an `authorization` value.
    async fn token(&self, user: &str, datasets: J) -> String {
        let (code, j) = self
            .call(
                "POST",
                "/api/v1/auth/tokens",
                user,
                json!({ "name": format!("{user}-t"), "datasets": datasets }),
            )
            .await;
        assert!(code.is_success(), "{code} {j}");
        format!("Bearer {}", j["token"].as_str().unwrap())
    }

    fn principal(&self, user: &str) -> Principal {
        self.st.auth.as_ref().unwrap().user_principal(user).unwrap()
    }
}

/// Every governance mutation needs write: a reader holding a role, and a read-only
/// token of an approver, only read. A minted token acts for its owner.
#[tokio::test]
async fn mutations_need_write_and_tokens_act_for_their_owner() {
    let s = server();
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            json!({
                "branch": "main",
                "editors": ["user:ed", "user:reader"],
                "reviewers": ["user:reader"],
                "approvers": ["user:app1", "user:reader"],
            }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    s.edit("ed", "dev", "urn:c").await;
    // a reader cannot open a request, though it is an editor
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "reader",
            json!({ "vocabulary": "onto", "source": "dev", "title": "x" }),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    // the editor's token opens one in its owner's name
    let ed = s.token("ed", json!({ "ds": "write" })).await;
    let id = s.open(&ed).await;
    let (_, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
            "ed",
            J::Null,
        )
        .await;
    assert_eq!(j["author"], "user:ed");
    let head = s.head("dev");
    for (who, verdict) in [
        ("reader", "approve"),
        ("reader", "changes"),
        ("reader", "comment"),
    ] {
        let (code, j) = s.review(&id, who, verdict, Some(head)).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{verdict}: {j}");
    }
    let uri = format!("/api/v1/datasets/ds/change-requests/{id}");
    let (code, _) = s
        .call("PATCH", &uri, "reader", json!({ "status": "rejected" }))
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    // a read-only token of an approver reads and lists, and changes nothing
    let ro = s.token("app1", json!({ "ds": "read" })).await;
    let (code, j) = s.call("GET", &uri, &ro, J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["yourRoles"], json!(["reviewer", "approver"]));
    let (code, _) = s
        .call("GET", "/api/v1/datasets/ds/change-requests", &ro, J::Null)
        .await;
    assert_eq!(code, StatusCode::OK);
    let (code, j) = s.review(&id, &ro, "approve", Some(head)).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    let (code, _) = s
        .call("PATCH", &uri, &ro, json!({ "status": "rejected" }))
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    // the approver's write token approves in its owner's name and merges
    let rw = s.token("app1", json!({ "ds": "write" })).await;
    let (code, j) = s.review(&id, &rw, "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["approvals"]["approvedBy"], json!(["user:app1"]));
    let merge = format!("/api/v1/datasets/ds/change-requests/{id}/merge");
    let (code, j) = s.call("POST", &merge, &ro, J::Null).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{j}");
    assert!(!s.has("urn:c").await);
    let (code, j) = s.call("POST", &merge, &rw, J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert!(s.has("urn:c").await);
}

/// Records follow a dataset's rename, and a dataset made again under a name starts
/// without the old one's records.
#[tokio::test]
async fn records_follow_a_rename_and_a_new_dataset_starts_empty() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    s.st.rename("ds", "ds2").unwrap();
    let (code, j) = s
        .call("GET", "/api/v1/datasets/ds2/vocabularies", "alice", J::Null)
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["vocabularies"][0]["dataset"], "ds2");
    let (code, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds2/change-requests/{id}"),
            "alice",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["dataset"], "ds2");
    // a dataset made under the old name has none of them
    s.st.create("ds", DbType::Persistent).unwrap();
    let (_, j) = s
        .call("GET", "/api/v1/datasets/ds/vocabularies", "alice", J::Null)
        .await;
    assert_eq!(j["vocabularies"], json!([]));
    let (code, _) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
            "alice",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    // deleting a dataset forgets its records
    assert!(s.st.delete("ds2").unwrap());
    let b = s.st.governance.read().unwrap();
    assert!(b.vocabularies.is_empty() && b.requests.is_empty());
}

/// A source branch deleted and made again under its name is another branch: the
/// request's source is gone, it cannot merge, and the new branch takes a new request.
#[tokio::test]
async fn a_recreated_source_branch_is_another_branch() {
    let s = server();
    s.govern(&["user:app1"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    s.review(&id, "app1", "approve", Some(head)).await;
    let (code, j) = s
        .call(
            "DELETE",
            "/api/v1/datasets/ds/branches/dev?force=true",
            "alice",
            J::Null,
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/branches",
            "alice",
            json!({ "name": "dev" }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    s.edit("ed", "dev", "urn:other").await;
    let (_, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(j["sourceGone"], true, "{j}");
    assert_eq!(j["state"], "review");
    let (code, j) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/change-requests/{id}/merge"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "source-gone");
    assert!(!s.has("urn:other").await);
    let id2 = s.open("ed").await;
    assert_ne!(id, id2);
}

/// Two merges of one request at once: one merges, the other is refused, and the
/// request records one merge.
#[tokio::test]
async fn concurrent_merges_of_one_request_merge_once() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    s.review(&id, "app1", "approve", Some(head)).await;
    let merge = format!("/api/v1/datasets/ds/change-requests/{id}/merge");
    let main = s.head("main");
    let (a, b) = tokio::join!(
        s.call("POST", &merge, "app1", J::Null),
        s.call("POST", &merge, "app2", J::Null)
    );
    let codes = [a.0, b.0];
    assert_eq!(
        codes.iter().filter(|c| **c == StatusCode::OK).count(),
        1,
        "{a:?} {b:?}"
    );
    assert!(codes.contains(&StatusCode::CONFLICT), "{a:?} {b:?}");
    assert_eq!(s.head("main"), main + 1);
    let (_, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(j["state"], "merged");
    let merged = j["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "merged")
        .count();
    assert_eq!(merged, 1);
}

/// The admission of a merge decides under the file's lock: a request for changes or a
/// role change recorded after the route's first check refuses it, and so does a
/// caller who lost the approver role.
#[tokio::test]
async fn admission_rechecks_approvals_and_roles_under_the_lock() {
    let s = server();
    s.govern(&["user:app1", "user:app2"]).await;
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    s.review(&id, "app1", "approve", Some(head)).await;
    let did = s.st.get("ds").unwrap().store.dataset_id();
    let app2 = s.principal("app2");
    let admit = |p: &Principal| {
        s.st.governance
            .update(|b| crate::governance::admit(b, &s.st, p, did, &id, head, "user:app2"))
    };
    // a request for changes lands between the route's check and the intent
    let mut changes = Event::new(EventKind::Review, "user:rev");
    changes.verdict = Some(Verdict::Changes);
    changes.role = Some(Role::Reviewer);
    changes.head = Some(head);
    changes.revision = Some(1);
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests[0].events.push(changes.clone());
            Ok(())
        })
        .unwrap();
    let e = admit(&app2).unwrap_err();
    assert_eq!(
        axum::response::IntoResponse::into_response(e).status(),
        StatusCode::CONFLICT
    );
    // the reviewer withdraws it; a role change then dismisses the approval
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.requests[0].events.pop();
            Ok(())
        })
        .unwrap();
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.vocabularies[0].revision += 1;
            Ok(())
        })
        .unwrap();
    assert!(admit(&app2).is_err());
    // a caller who is no longer an approver is refused, whatever the approvals
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.vocabularies[0].revision -= 1;
            b.vocabularies[0].approvers = vec!["user:app1".into()];
            Ok(())
        })
        .unwrap();
    let e = admit(&app2).unwrap_err();
    assert_eq!(
        axum::response::IntoResponse::into_response(e).status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        s.st.governance.read().unwrap().requests[0]
            .merging
            .is_none()
    );
    // and an admitted merge records its intent
    s.st.governance
        .update(|b| -> Result<(), Refusal> {
            b.vocabularies[0].approvers = vec!["user:app1".into(), "user:app2".into()];
            Ok(())
        })
        .unwrap();
    // app1 approved, so app2 merges on that approval
    assert!(admit(&app2).is_ok());
    assert!(
        s.st.governance.read().unwrap().requests[0]
            .merging
            .is_some()
    );
}

/// Approvals through `group:` and `role:` entries count only while the membership can
/// be read now: for the caller, and for configured users through the auth
/// configuration. Other accounts' group approvals do not count.
#[tokio::test]
async fn group_and_role_approvals_are_verified_now() {
    let s = server();
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/vocabularies/onto",
            "alice",
            json!({
                "branch": "main",
                "editors": ["user:ed"],
                "approvers": ["role:stewards", "group:ops", "user:app1"],
                "requiredApprovals": 2,
            }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    s.edit("ed", "dev", "urn:c").await;
    let id = s.open("ed").await;
    let head = s.head("dev");
    // app2 is a steward through the auth configuration
    let (code, j) = s.review(&id, "app2", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    let e = j["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(e["via"], "role:stewards");
    assert_eq!(j["state"], "review");
    let (code, j) = s.review(&id, "app1", "approve", Some(head)).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["state"], "approved", "{j}");
    let b = s.st.governance.read().unwrap();
    let r = &b.requests[0];
    let v = &b.vocabularies[0];
    let app1 = s.principal("app1");
    let verifier = Verifier {
        caller: &app1,
        auth: s.st.auth.as_deref(),
    };
    assert!(verifier.holds_now(v, "user:app2", "role:stewards"));
    assert!(verifier.holds_now(v, "user:app1", "user:app1"));
    // an OIDC account's group membership is not known now, and a user gone from the
    // configuration holds nothing
    assert!(!verifier.holds_now(v, "oidc:carol", "group:ops"));
    assert!(!verifier.holds_now(v, "user:ghost", "role:stewards"));
    // an entry no longer listed holds nothing
    assert!(!verifier.holds_now(v, "user:app2", "role:other"));
    let mut forged = r.clone();
    let mut e = Event::new(EventKind::Review, "oidc:carol");
    e.verdict = Some(Verdict::Approve);
    e.role = Some(Role::Approver);
    e.head = Some(head);
    e.revision = Some(v.revision);
    e.via = Some("group:ops".into());
    forged.events.retain(|e| e.by != "user:app2");
    forged.events.push(e);
    let a = forged.approvals(v, head, &verifier);
    assert_eq!(a.approved_by, vec!["user:app1".to_string()]);
    assert!(!a.approved);
}

/// A governed branch that also requires gate suites (item 1136) meets them on a
/// change-request merge: a failing gate refuses it and leaves the request in review.
#[tokio::test]
async fn a_change_request_merge_meets_the_branchs_gate_suites() {
    const SUITE: &str = "urn:example:release";
    const CHECK: &str = "urn:example:release#no-bad";
    let s = server();
    let store = &s.st.get("ds").unwrap().store;
    store.set_branch_protected("main", false).unwrap();
    let (code, j) = s
        .send(
            "POST",
            "/ds/update",
            "alice",
            "application/sparql-update",
            format!(
                "PREFIX chk: <urn:x-sparkles:checks#>
                 INSERT DATA {{ GRAPH <{SUITE}> {{
                   <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
                   <{CHECK}> a chk:QueryCheck ; chk:query \"SELECT ?s WHERE {{ ?s a <urn:Bad> }}\" .
                 }} }}"
            ),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    store.set_branch_protected("main", true).unwrap();
    let (code, j) = s
        .call(
            "PUT",
            "/api/v1/datasets/ds/branches/main/gate",
            "alice",
            json!({ "suites": [SUITE] }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    s.govern(&["user:app1"]).await;
    // the source carries the suite's graph from main and one bad resource
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/branches",
            "alice",
            json!({ "name": "work" }),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    let (code, j) = s
        .send(
            "POST",
            "/ds/update?branch=work",
            "ed",
            "application/sparql-update",
            "INSERT DATA { <urn:x> a <urn:Bad> }".into(),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    let before = s.head("main");
    let (code, preview) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge",
            "ed",
            json!({"source":"work","dryRun":true}),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{preview}");
    assert_eq!(preview["gate"]["passed"], false, "{preview}");
    let ds = s.st.get("ds").unwrap();
    let limits = &sparkles_runtime::settings::gate::GATE;
    sparkles_runtime::settings::store_runtime(&s.st, &ds, limits, &json!({"gateReportBytes":1}))
        .unwrap();
    let (code, bounded) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge",
            "ed",
            json!({"source":"work","dryRun":true}),
        )
        .await;
    assert!(
        code.is_client_error() || code.is_server_error(),
        "{code} {bounded}"
    );
    assert_eq!(bounded["budget"], "result-bytes", "{bounded}");
    assert_eq!(bounded["limit"], 1);
    sparkles_runtime::settings::store_runtime(&s.st, &ds, limits, &json!({})).unwrap();
    let (code, proposal) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge-requests",
            "ed",
            json!({"title":"Bad","source":"work"}),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["gate"]["passed"], false, "{proposal}");
    assert_eq!(s.head("main"), before);
    let (code, j) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/change-requests",
            "ed",
            json!({ "vocabulary": "onto", "source": "work", "title": "Bad", "review": true }),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{j}");
    let id = j["id"].as_str().unwrap().to_string();
    let head = s.head("work");
    s.review(&id, "app1", "approve", Some(head)).await;
    let merge = format!("/api/v1/datasets/ds/change-requests/{id}/merge");
    let main = s.head("main");
    let (code, j) = s.call("POST", &merge, "app1", J::Null).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{j}");
    assert_eq!(j["code"], "gate-failed");
    assert_eq!(s.head("main"), main);
    let (_, j) = s
        .call(
            "GET",
            &format!("/api/v1/datasets/ds/change-requests/{id}"),
            "app1",
            J::Null,
        )
        .await;
    assert_eq!(j["state"], "approved", "{j}");
    assert_eq!(j["merging"], false);
    // fixed on the source, approved again, it merges through the gate
    let (code, j) = s
        .send(
            "POST",
            "/ds/update?branch=work",
            "ed",
            "application/sparql-update",
            "DELETE DATA { <urn:x> a <urn:Bad> }".into(),
        )
        .await;
    assert!(code.is_success(), "{code} {j}");
    s.review(&id, "app1", "approve", Some(s.head("work"))).await;
    let (code, j) = s.call("POST", &merge, "app1", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(s.state(&id, "app1").await, "merged");
}

#[path = "tests_r2.rs"]
mod tests_r2;
#[path = "tests_r3.rs"]
mod tests_r3;

#[tokio::test]
async fn protected_merge_requests_bind_the_approval_and_check_branch_access() {
    let s = server();
    let path = "/api/v1/datasets/ds/merge-requests";
    s.edit("ed", "dev", "urn:New").await;
    let create = json!({"title":"Class","source":"dev","review":true});
    assert_eq!(
        s.call("POST", path, "reader", create.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let (code, r) = s.call("POST", path, "ed", create).await;
    assert_eq!(code, StatusCode::CREATED, "{r}");
    let item = format!("{path}/{}", r["id"].as_str().unwrap());
    let reviews = format!("{item}/reviews");
    let publish = format!("{item}/merge");
    assert_eq!(
        s.call("GET", &item, "mainr", J::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.call("GET", path, "mainr", J::Null).await.1["requests"],
        json!([])
    );
    let approve = json!({"revision":1,"verdict":"approve"});
    for user in ["ed", "reader"] {
        assert_eq!(
            s.call("POST", &reviews, user, approve.clone()).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let (code, r) = s.call("POST", &reviews, "rev", approve.clone()).await;
    assert_eq!(code, StatusCode::OK, "{r}");
    assert_eq!(r["status"], "approved");
    assert_eq!(
        s.call("POST", &reviews, "rev", approve).await.0,
        StatusCode::CONFLICT
    );
    let (code, r) = s.call("POST", &publish, "ed", json!({"revision":2})).await;
    assert_eq!(code, StatusCode::OK, "{r}");
    let r = s.call("GET", &item, "ed", J::Null).await.1;
    assert_eq!(r["status"], "merged", "{r}");
    assert_eq!(r["commit"], s.head("main"));
    assert_eq!(r["reviews"][0]["by"], "user:rev");
}

#[tokio::test]
async fn merge_request_http_completion_survives_concurrent_recovery_and_pruning() {
    use sparkles::store::merge_requests::Status;
    use uuid::Uuid;

    for prune in [false, true] {
        let s = server_with_kind(DbType::Mem);
        s.edit("ed", "dev", "urn:New").await;
        let path = "/api/v1/datasets/ds/merge-requests";
        let (code, proposal) = s
            .call(
                "POST",
                path,
                "ed",
                json!({"title":"Class","source":"dev","review":true}),
            )
            .await;
        assert_eq!(code, StatusCode::CREATED, "{proposal}");
        let id: Uuid = proposal["id"].as_str().unwrap().parse().unwrap();
        let item = format!("{path}/{id}");
        let (code, review) = s
            .call(
                "POST",
                &format!("{item}/reviews"),
                "rev",
                json!({"revision":1,"verdict":"approve"}),
            )
            .await;
        assert_eq!(code, StatusCode::OK, "{review}");
        let ds = s.st.get("ds").unwrap();
        let store = &ds.store;
        let mut draft = (*store.merge_request(id).unwrap().unwrap()).clone();
        let seq = draft.target_head + 1;
        draft.status = Status::Draft;
        draft.revision = 1;
        draft.reviews.clear();
        draft.created = "9999-01-01".into();
        for _ in 1..4096 {
            draft.id = Uuid::new_v4();
            store
                .save_merge_request(draft.clone(), &Default::default())
                .unwrap();
        }
        // Interleave another admission after the worker sees the approval
        // but before its compare-and-replace. Updating only needs recovery,
        // while inserting also prunes the just-completed request.
        store.set_failpoint(
            "merge-request-before-completion",
            Some(Arc::new(move |store| {
                let mut next = draft.clone();
                next.target_head = seq;
                if prune {
                    next.id = Uuid::new_v4();
                } else {
                    next.revision += 1;
                    next.status = Status::Rejected;
                }
                store.save_merge_request(next, &Default::default()).unwrap();
                let live = store.merge_request(id).unwrap();
                if prune {
                    assert!(live.is_none());
                } else {
                    assert_eq!(live.unwrap().status, Status::Merged);
                }
            })),
        );
        let (code, response) = s
            .call(
                "POST",
                &format!("{item}/merge"),
                "rev",
                json!({"revision":2}),
            )
            .await;
        store.set_failpoint("merge-request-before-completion", None);
        assert_eq!(code, StatusCode::OK, "{response}");
        assert_eq!(s.head("main"), seq);
        let live = store.merge_request(id).unwrap();
        assert_eq!(live.is_none(), prune);
        if let Some(live) = live {
            assert_eq!(live.status, Status::Merged);
            assert_eq!(live.commit, Some(seq));
            assert_eq!(live.revision, 3);
        }
    }
}

#[tokio::test]
async fn merge_requests_refuse_a_new_source_head() {
    let s = server();
    s.edit("ed", "dev", "urn:New").await;
    let (_, r) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge-requests",
            "ed",
            json!({"title":"Class","source":"dev","review":true}),
        )
        .await;
    let path = format!(
        "/api/v1/datasets/ds/merge-requests/{}",
        r["id"].as_str().unwrap()
    );
    let (code, r) = s
        .call(
            "POST",
            &format!("{path}/reviews"),
            "rev",
            json!({"revision":1,"verdict":"approve"}),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{r}");
    let before = s.head("main");
    s.edit("ed", "dev", "urn:Newer").await;
    let (code, r) = s
        .call(
            "POST",
            &format!("{path}/merge"),
            "rev",
            json!({"revision":2}),
        )
        .await;
    assert!(code.is_client_error(), "{code} {r}");
    assert_eq!(s.head("main"), before);
    assert_eq!(s.call("GET", &path, "rev", J::Null).await.1["stale"], true);
    let (code, r) = s
        .call(
            "PATCH",
            &path,
            "ed",
            json!({"revision":2,"status":"rejected"}),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{r}");
}

#[tokio::test]
async fn merge_requests_hidden_on_the_source_are_absent_from_a_clone() {
    let s = server();
    s.edit("ed", "dev", "urn:New").await;
    let (code, r) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge-requests",
            "ed",
            json!({"title":"Private","source":"dev","review":true}),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{r}");
    let (code, task) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/clone?name=copy",
            "cloner",
            J::Null,
        )
        .await;
    assert_eq!(code, StatusCode::ACCEPTED, "{task}");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let state =
                s.st.tasks
                    .lock()
                    .iter()
                    .find(|t| t.id == task["id"].as_str().unwrap())
                    .unwrap()
                    .clone();
            if !state.active() {
                assert_eq!(state.state, "done", "{state:?}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        s.st.get("ds")
            .unwrap()
            .store
            .merge_requests()
            .unwrap()
            .len(),
        1
    );
    assert!(
        s.st.get("copy")
            .unwrap()
            .store
            .merge_requests()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn merge_request_recovery_requires_a_trusted_marker_and_the_reviewed_source() {
    for (moved_first, reviewed) in [(false, true), (false, false), (true, false)] {
        let s = server();
        s.edit("ed", "dev", "urn:Reviewed").await;
        let (_, r) = s
            .call(
                "POST",
                "/api/v1/datasets/ds/merge-requests",
                "ed",
                json!({"title":"Class","source":"dev","review":true}),
            )
            .await;
        let id = r["id"].as_str().unwrap();
        let path = format!("/api/v1/datasets/ds/merge-requests/{id}");
        let (code, r) = s
            .call(
                "POST",
                &format!("{path}/reviews"),
                "rev",
                json!({"revision":1,"verdict":"approve"}),
            )
            .await;
        assert_eq!(code, StatusCode::OK, "{r}");
        if moved_first {
            s.edit("ed", "dev", "urn:Newer").await;
        }
        // Neither an ordinary merge at the reviewed slot nor a matching
        // human-readable message establishes request publication.
        let (code, _) = s
            .call(
                "POST",
                "/api/v1/datasets/ds/merge",
                "rev",
                json!({
                    "source":"dev","message":format!("sparkles:merge-request:{id}:2")
                }),
            )
            .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        if reviewed {
            // Simulate loss of the final definition write after publication.
            let o = sparkles::branch::MergeOptions {
                merge_request: Some((id.parse().unwrap(), 2)),
                reviewed_suites: Some(vec![]),
                ..Default::default()
            };
            s.st.get("ds")
                .unwrap()
                .store
                .merge("dev", "main", &o)
                .unwrap();
        } else {
            let (code, r) = s
                .call(
                    "POST",
                    "/api/v1/datasets/ds/merge",
                    "rev",
                    json!({
                        "source":"dev","message":format!("merge request {id}")
                    }),
                )
                .await;
            assert_eq!(code, StatusCode::OK, "{r}");
        }
        if !moved_first {
            s.edit("ed", "dev", "urn:Newer").await;
        }
        let (code, r) = s.call("GET", &path, "rev", J::Null).await;
        assert_eq!(code, StatusCode::OK, "{r}");
        if !reviewed {
            assert_eq!(r["status"], "approved", "{r}");
            assert_eq!(r["stale"], true);
            assert!(r["commit"].is_null());
        } else {
            assert_eq!(r["status"], "merged", "{r}");
            assert_eq!(r["commit"], s.head("main"));
        }
    }
}

#[tokio::test]
async fn merge_request_abandoned_draft_can_be_closed_by_dataset_admin_only() {
    let s = server();
    s.edit("ed", "dev", "urn:Draft").await;
    let (code, r) = s
        .call(
            "POST",
            "/api/v1/datasets/ds/merge-requests",
            "ed",
            json!({"title":"Draft","source":"dev"}),
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{r}");
    let path = format!(
        "/api/v1/datasets/ds/merge-requests/{}",
        r["id"].as_str().unwrap()
    );
    let close = json!({"revision":1,"status":"rejected"});
    assert_eq!(
        s.call("PATCH", &path, "rev", close.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.call(
            "PATCH",
            &path,
            "alice",
            json!({"revision":1,"status":"review"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (code, r) = s.call("PATCH", &path, "alice", close).await;
    assert_eq!(code, StatusCode::OK, "{r}");
    assert_eq!(r["status"], "rejected");
}
