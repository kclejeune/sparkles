#[allow(unused_imports)]
mod parent_imports {
    pub use axum::Extension;
    pub use axum::body::Bytes;
    pub use axum::extract::{DefaultBodyLimit, Path, State};
    pub use axum::http::{HeaderMap, StatusCode, header};
    pub use axum::response::IntoResponse;
    pub use axum::routing::{get, post};
    pub use axum::{Json, Router};
    pub use base64::Engine as _;
    pub use oxrdf::NamedNode;
    pub use parking_lot::{Mutex, RwLock};
    pub use serde::{Deserialize, Serialize};
    pub use serde_json::{Value as J, json};
    pub use sha2::{Digest, Sha256};
    pub use sparkles::branch::{ConflictScope, MAIN, Take, valid_name as valid_branch_name};
    pub use sparkles::git::{
        GitEffectHook, GitError, GitImportOptions, GitImportStage, GitMergePolicy, ReadOptions,
        canonical_git_ref, tracking_branch_name, validate_git_ref,
    };
    pub use sparkles::jobs::{
        Caller, Claimed, Definition, Failure, GIT_IMPORT_SUBMITTER, GIT_IMPORT_WORKER,
        KIND_GIT_IMPORT, MAX_IDEMPOTENCY_KEY_BYTES, Publication, Settings, Submission,
    };
    pub use sparkles_runtime::auth::{Endpoint, Level, Principal};
    pub use sparkles_runtime::http::{AdminBody, ApiResult, blocking, err, err_code, main_dataset};
    pub use sparkles_runtime::notify::config::SecretRef;
    pub use sparkles_runtime::notify::sign::{hmac_sha256, key_of};
    pub use sparkles_runtime::state::AppState;
    pub use std::collections::{BTreeMap, HashMap, HashSet};
    pub use std::fs;
    pub use std::io::Write;
    pub use std::path::{Component, Path as FsPath, PathBuf};
    pub use std::sync::Arc;
    pub use std::sync::atomic::{AtomicU64, Ordering};
    pub use std::time::{Duration, SystemTime, UNIX_EPOCH};
    pub use uuid::Uuid;
}
#[allow(unused_imports)]
use parent_imports::*;

use crate::router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::HeaderValue;
use oxrdf::{GraphName, Literal, Quad};
use sparkles::git::{
    GitExportOptions, collect_dataset_quads, datasets_isomorphic, export_branch_to_git,
};
use sparkles::store::{Store, StoreOptions};
use sparkles_runtime::git_sync::*;
use sparkles_runtime::notify::sign::standard;
use sparkles_runtime::state::DbType;
use tower::ServiceExt;

const SECRET: &str = "whsec_test_git_sync_secret";

fn quad(s: &str, label: &str) -> Quad {
    Quad::new(
        NamedNode::new_unchecked(s),
        NamedNode::new_unchecked("http://www.w3.org/2000/01/rdf-schema#label"),
        Literal::new_simple_literal(label),
        GraphName::DefaultGraph,
    )
}

/// A source dataset and its export to `<root>/<rel>`.
struct Source {
    _dir: tempfile::TempDir,
    ds: sparkles::Dataset,
    repo: PathBuf,
}

impl Source {
    fn new(root: &FsPath, rel: &str, quads: &[Quad]) -> Source {
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::from_store(
            Store::open(&dir.path().join("src"), StoreOptions::default()).unwrap(),
        );
        let repo = root.join(rel);
        fs::create_dir_all(&repo).unwrap();
        let s = Source {
            _dir: dir,
            ds,
            repo,
        };
        s.add(quads);
        s
    }

    fn add(&self, quads: &[Quad]) -> String {
        self.ds
            .transaction(|tx| {
                for q in quads {
                    tx.insert(q.as_ref())?;
                }
                Ok(())
            })
            .unwrap();
        export_branch_to_git(&self.ds, &self.repo, &GitExportOptions::default())
            .unwrap()
            .head_git_sha
    }
}

struct Server {
    _dir: tempfile::TempDir,
    root: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server_with(state: AppState, dir: tempfile::TempDir) -> Server {
    let root = tempfile::tempdir().unwrap();
    state
        .git_sync
        .set_root(Some(fs::canonicalize(root.path()).unwrap()));
    state.attach("vocab", DbType::Persistent, None).unwrap();
    let secrets_dir = state.settings.server.secrets_dir().unwrap();
    fs::create_dir_all(&secrets_dir).unwrap();
    fs::write(secrets_dir.join("gh-vocab-hook"), SECRET).unwrap();
    state.set_phase(sparkles_runtime::obs::Phase::Ready);
    let state = Arc::new(state);
    let app = router(state.clone());
    Server {
        _dir: dir,
        root,
        state,
        app,
    }
}

fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    server_with(state, dir)
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> (StatusCode, J, Option<String>) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    if !body.is_empty() {
        req = req.header("content-type", "application/json");
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let loc = res
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(J::Null),
        loc,
    )
}

fn remote(rel: &str) -> J {
    json!({
        "repoPath": rel,
        "defaultRef": "main",
        "mergePolicy": "fast-forward",
        "webhook": {
            "enabled": true,
            "signingSecret": { "secret": "gh-vocab-hook" },
            "signatureScheme": "auto"
        }
    })
}

async fn put_config(app: &Router, remotes: J) -> (StatusCode, J) {
    let body = json!({ "formatVersion": 1, "remotes": remotes }).to_string();
    let (s, j, _) = call(
        app,
        "PUT",
        "/api/v1/datasets/vocab/settings/git-sync",
        &[],
        body.into_bytes(),
    )
    .await;
    (s, j)
}

/// Astra r2 12: a real response body matches the OpenAPI document's schema.
fn matches_document(method: &str, path: &str, status: &str, body: &J) {
    let doc = sparkles_runtime::openapi::build("test");
    let schema = if path == "/api/v1/datasets/{ds}/settings/git-sync" {
        let op = &doc["paths"][sparkles_runtime::http::catalog::SETTINGS][method];
        let variant = op["x-sparkles-kinds"]["git-sync"]["responseVariant"]
            .as_u64()
            .unwrap();
        &op["responses"][status]["content"]["application/json"]["schema"]["anyOf"][variant as usize]
    } else {
        &doc["paths"][path][method]["responses"][status]["content"]["application/json"]["schema"]
    };
    assert!(!schema.is_null(), "{method} {path} {status} has no schema");
    if let Some(why) = sparkles_openapi::mismatch(&doc, schema, body, "body") {
        panic!("{method} {path} {status}: {why}\n{body}");
    }
}

const WEBHOOK: &str = "/api/v1/datasets/{ds}/git-sync/webhook/{remote}";

fn github_headers(body: &[u8], delivery: &str) -> Vec<(&'static str, String)> {
    let mac = hmac_sha256(SECRET.as_bytes(), body);
    let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
    vec![
        ("x-github-event", "push".into()),
        ("x-github-delivery", delivery.into()),
        ("x-hub-signature-256", format!("sha256={hex}")),
    ]
}

async fn push(
    app: &Router,
    remote: &str,
    sha: &str,
    delivery: &str,
) -> (StatusCode, J, Option<String>) {
    let body = json!({"ref": "refs/heads/main", "after": sha})
        .to_string()
        .into_bytes();
    let h = github_headers(&body, delivery);
    call(
        app,
        "POST",
        &format!("/api/v1/datasets/vocab/git-sync/webhook/{remote}"),
        &h,
        body,
    )
    .await
}

async fn wait_run(app: &Router, loc: &str) -> J {
    for _ in 0..400 {
        let (s, j, _) = call(app, "GET", loc, &[], Vec::new()).await;
        assert_eq!(s, StatusCode::OK, "{j}");
        if matches!(
            j["state"].as_str(),
            Some("succeeded" | "failed" | "retry-wait")
        ) {
            return j;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("run {loc} did not finish");
}

#[test]
fn config_refuses_unknown_version_inline_secret_urls_and_escapes() {
    let (_, code, _) =
        GitSyncConfig::from_slice(br#"{"formatVersion": 99, "remotes": {}}"#).unwrap_err();
    assert_eq!(code, "unsupported-format-version");
    let inline = br#"{"formatVersion": 1, "remotes": {"origin": {"repoPath": "r",
            "webhook": {"enabled": true, "signingSecret": "super-secret-plaintext"}}}}"#;
    let (_, code, msg) = GitSyncConfig::from_slice(inline).unwrap_err();
    assert_eq!(code, "invalid-request");
    assert!(!msg.contains("super-secret-plaintext"), "{msg}");
    for remote in [
        json!({"repoPath": "/abs/repo"}),
        json!({"repoPath": "../up"}),
        json!({"repoPath": "a/../b"}),
        json!({"repoPath": "r", "fetchRemote": "https://user:pw@example.org/x.git"}),
        json!({"repoPath": "r", "fetchRemote": "ext::sh -c id"}),
        json!({"repoPath": "r", "targetBranch": "git/origin/main"}),
        json!({"repoPath": "r", "defaultRef": "refs/notes/x"}),
        json!({"repoPath": "r", "allowedRefs": ["refs/heads/*x*"]}),
    ] {
        let body = json!({"formatVersion": 1, "remotes": {"origin": remote}}).to_string();
        assert!(
            GitSyncConfig::from_slice(body.as_bytes()).is_err(),
            "{remote}"
        );
    }
    let ok = json!({"formatVersion": 1, "remotes": {"origin": {"repoPath": "team/vocab",
        "fetchRemote": "upstream", "allowedRefs": ["main", "refs/tags/*"]}}});
    let cfg = GitSyncConfig::from_slice(ok.to_string().as_bytes()).unwrap();
    let r = &cfg.remotes["origin"];
    assert!(r.allows_ref("main") && r.allows_ref("refs/heads/main"));
    assert!(r.allows_ref("refs/tags/v1"));
    assert!(!r.allows_ref("refs/heads/tags/v1") && !r.allows_ref("dev"));
}

#[test]
fn signatures_and_derived_keys() {
    let body = br#"{"ref":"refs/heads/main","after":"0123456789abcdef0123456789abcdef01234567"}"#;
    let wh = GitWebhookConfig {
        enabled: true,
        signing_secret: SecretRef {
            secret: "gh-hook".into(),
        },
        signature_scheme: WebhookSignatureScheme::Auto,
        max_timestamp_skew_secs: 300,
        job_definition: DEFAULT_JOB_DEFINITION.into(),
    };
    let mut h = HeaderMap::new();
    for (k, v) in github_headers(body, "deliv-1") {
        h.insert(k, HeaderValue::from_str(&v).unwrap());
    }
    assert_eq!(
        verify_webhook_signature(&wh, SECRET, &h, body, 1_700_000_000).unwrap(),
        Signed::Body
    );
    assert!(verify_webhook_signature(&wh, SECRET, &h, b"{}", 1_700_000_000).is_err());
    let now = 1_700_000_000i64;
    let sig = standard(&key_of(SECRET), "msg_1", now, body);
    let mut sh = HeaderMap::new();
    sh.insert("webhook-id", HeaderValue::from_static("msg_1"));
    sh.insert(
        "webhook-timestamp",
        HeaderValue::from_str(&now.to_string()).unwrap(),
    );
    sh.insert("webhook-signature", HeaderValue::from_str(&sig).unwrap());
    assert_eq!(
        verify_webhook_signature(&wh, SECRET, &sh, body, now + 10).unwrap(),
        Signed::Id("msg_1".into())
    );
    assert!(verify_webhook_signature(&wh, SECRET, &sh, body, now + 301).is_err());
    // keys never collide by truncation or dropped characters
    let long = "x".repeat(300);
    assert_ne!(
        derived_key("standard", &[b"origin", format!("{long}a").as_bytes()]),
        derived_key("standard", &[b"origin", format!("{long}b").as_bytes()])
    );
    assert_ne!(
        derived_key("standard", &[b"origin", b"a b"]),
        derived_key("standard", &[b"origin", b"ab"])
    );
    assert_ne!(
        derived_key("standard", &[b"ori", b"gin:x"]),
        derived_key("standard", &[b"origin", b":x"])
    );
    assert!(derived_key("github", &[b"o", &[0u8; 2048]]).len() <= MAX_IDEMPOTENCY_KEY_BYTES);
}

/// Webhooks and manual triggers over HTTP: refusal, replay keyed by the signed body,
/// a dispatcher that runs the queued work, and repeated fast-forward syncs.
#[tokio::test]
async fn webhook_and_sync_end_to_end_over_http() {
    let srv = server();
    let src = Source::new(
        srv.root.path(),
        "vocab-repo",
        &[quad("http://example.org/T1", "one")],
    );
    let (s, j) = put_config(&srv.app, json!({ "origin": remote("vocab-repo") })).await;
    assert_eq!(s, StatusCode::OK, "{j}");

    // a bad signature, an unknown remote and an unknown dataset look the same
    let body = json!({"ref": "refs/heads/main"}).to_string().into_bytes();
    let bad = vec![
        ("x-github-event", "push".to_string()),
        ("x-hub-signature-256", format!("sha256={}", "0".repeat(64))),
    ];
    for uri in [
        "/api/v1/datasets/vocab/git-sync/webhook/origin",
        "/api/v1/datasets/vocab/git-sync/webhook/nope",
        "/api/v1/datasets/nope/git-sync/webhook/origin",
    ] {
        let (s, j, _) = call(&srv.app, "POST", uri, &bad, body.clone()).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(j["code"], "invalid-webhook-signature", "{uri}: {j}");
    }

    // accepted before the dispatcher runs, as across a restart
    let head = run_git_head(&src.repo);
    let (s, j, loc) = push(&srv.app, "origin", &head, "delivery-100").await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    assert_eq!(j["trackingBranch"], "git/origin/main");
    let loc = loc.unwrap();
    // the same signed body under another delivery id is a replay
    let (s, j2, _) = push(&srv.app, "origin", &head, "delivery-other").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(j2["replayed"], true);
    assert_eq!(j2["run"], j["run"]);
    matches_document("post", WEBHOOK, "202", &j);
    matches_document("post", WEBHOOK, "200", &j2);
    // Astra r2 13: saving the configuration again keeps a delivery's replay key
    let (s, _) = put_config(&srv.app, json!({ "origin": remote("vocab-repo") })).await;
    assert_eq!(s, StatusCode::OK);
    let (s, j3, _) = push(&srv.app, "origin", &head, "delivery-third").await;
    assert_eq!((s, &j3["run"]), (StatusCode::OK, &j["run"]), "{j3}");
    // a null target branch is saved as null and matches the document
    let mut nulled = remote("vocab-repo");
    nulled["targetBranch"] = J::Null;
    let (s, saved) = put_config(&srv.app, json!({ "origin": nulled })).await;
    assert_eq!(s, StatusCode::OK, "{saved}");
    let (s, got, _) = call(
        &srv.app,
        "GET",
        "/api/v1/datasets/vocab/settings/git-sync",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(got["remotes"]["origin"]["targetBranch"].is_null(), "{got}");
    matches_document(
        "get",
        "/api/v1/datasets/{ds}/settings/git-sync",
        "200",
        &got,
    );

    spawn(&srv.state);
    let run = wait_run(&srv.app, &loc).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let dst = srv.state.get("vocab").unwrap();
    assert!(datasets_isomorphic(
        collect_dataset_quads(&src.ds).unwrap(),
        collect_dataset_quads(&dst.dataset).unwrap()
    ));

    // a second and third push both fast-forward the untouched target (Sol 6)
    for (i, label) in ["two", "three"].iter().enumerate() {
        let sha = src.add(&[quad(&format!("http://example.org/T{}", i + 2), label)]);
        let (s, j, loc) = push(&srv.app, "origin", &sha, &format!("d-{label}")).await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        let run = wait_run(&srv.app, &loc.unwrap()).await;
        assert_eq!(run["state"], "succeeded", "{run}");
    }
    assert!(datasets_isomorphic(
        collect_dataset_quads(&src.ds).unwrap(),
        collect_dataset_quads(&dst.dataset).unwrap()
    ));

    // the tracking branch is reachable through the encoded name (Sol 14)
    let (s, j, _) = call(
        &srv.app,
        "GET",
        "/api/v1/datasets/vocab/branches/git%2Forigin%2Fmain",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    // and no caller creates a branch under git/ (Opus P2-10)
    let (s, _, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/branches",
        &[],
        json!({"name": "git/origin/evil"}).to_string().into_bytes(),
    )
    .await;
    assert!(s.is_client_error(), "{s}");

    // ping and a ref outside the allowlist are acknowledged without a run
    let ping = b"{}".to_vec();
    let mut h = github_headers(&ping, "ping-1");
    h[0].1 = "ping".into();
    let (s, j, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/webhook/origin",
        &h,
        ping,
    )
    .await;
    assert_eq!((s, j["event"].clone()), (StatusCode::OK, json!("ping")));
    matches_document("post", WEBHOOK, "200", &j);
    // Astra r2 16: a signed body that is not a push makes no run, whatever the
    // unsigned event header says
    let not_push = b"{\"zen\": \"ok\"}".to_vec();
    let h = github_headers(&not_push, "not-push-1");
    let (s, j, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/webhook/origin",
        &h,
        not_push.clone(),
    )
    .await;
    assert_eq!(
        (s, j["reason"].clone()),
        (StatusCode::OK, json!("not-a-push")),
        "{j}"
    );
    matches_document("post", WEBHOOK, "200", &j);
    let mut h = github_headers(&not_push, "not-push-2");
    h.remove(0);
    let (s, j, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/webhook/origin",
        &h,
        not_push,
    )
    .await;
    assert_eq!(
        (s, j["reason"].clone()),
        (StatusCode::OK, json!("unsupported-event")),
        "{j}"
    );
    let other = json!({"ref": "refs/heads/feature-x", "after": head})
        .to_string()
        .into_bytes();
    let h = github_headers(&other, "other-1");
    let (s, j, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/webhook/origin",
        &h,
        other,
    )
    .await;
    assert_eq!(
        (s, j["reason"].clone()),
        (StatusCode::OK, json!("ref-not-allowed"))
    );
    matches_document("post", WEBHOOK, "200", &j);

    // a manual sync, replayed by its key, and refused with a merge-policy override
    let body = json!({"idempotencyKey": "manual-1"})
        .to_string()
        .into_bytes();
    let (s, j, loc) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/remotes/origin/sync",
        &[],
        body.clone(),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let (s, j2, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/remotes/origin/sync",
        &[],
        body,
    )
    .await;
    assert_eq!((s, j2["run"].clone()), (StatusCode::OK, j["run"].clone()));
    // Astra r4 1: the ref is unchanged and the job ledger has written since the last
    // sync, and the mirror is still found up to date under the fast-forward policy
    let run = wait_run(&srv.app, &loc.unwrap()).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    assert!(datasets_isomorphic(
        collect_dataset_quads(&src.ds).unwrap(),
        collect_dataset_quads(&dst.dataset).unwrap()
    ));
    let (s, _, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/remotes/origin/sync",
        &[],
        json!({"mergePolicy": "merge"}).to_string().into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

fn run_git_head(repo: &FsPath) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Generic `/$/jobs` routes neither submit, claim nor retry Git sync runs (Sol 2).
#[tokio::test]
async fn generic_jobs_routes_refuse_git_import_runs() {
    let srv = server();
    let src = Source::new(srv.root.path(), "r", &[quad("http://example.org/a", "a")]);
    let (s, _) = put_config(&srv.app, json!({ "origin": remote("r") })).await;
    assert_eq!(s, StatusCode::OK);
    let head = run_git_head(&src.repo);
    let (s, _, loc) = push(&srv.app, "origin", &head, "d1").await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let sub = json!({"definition": "git-sync", "idempotencyKey": "k1",
        "payload": {"remote": "origin", "gitRef": "refs/tags/anything"}});
    let (s, j, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/jobs",
        &[],
        sub.to_string().into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
    let (s, _, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/jobs/claim",
        &[],
        json!({}).to_string().into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/jobs/claim",
        &[],
        json!({"definitions": ["git-sync"]})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // the queued webhook run is still there for the worker
    spawn(&srv.state);
    let run = wait_run(&srv.app, &loc.unwrap()).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let run_id = run["id"].as_str().unwrap();
    let (s, _, _) = call(
        &srv.app,
        "POST",
        &format!("/api/v1/datasets/vocab/jobs/{run_id}/retry"),
        &[],
        json!({"idempotencyKey": "again"}).to_string().into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Astra r2 3: a schedule cannot stage Git sync runs, even as its submitter
    let recurring = json!({"definition": {
        "definition": "git-sync",
        "principal": GIT_IMPORT_SUBMITTER,
        "schedule": {"kind": "interval", "everyMs": 1000}
    }});
    let (s, j, _) = call(
        &srv.app,
        "PUT",
        "/api/v1/datasets/vocab/jobs/recurring/sneaky",
        &[],
        recurring.to_string().into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
    // and the settings cannot reopen the definition to other principals
    let (s, settings, _) = call(
        &srv.app,
        "GET",
        "/api/v1/datasets/vocab/settings/jobs",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let mut opened = settings["settings"].clone();
    opened["definitions"]["git-sync"]["submitters"] = json!([]);
    opened["definitions"]["git-sync"]["workers"] = json!([]);
    let (s, j, _) = call(
        &srv.app,
        "PUT",
        "/api/v1/datasets/vocab/settings/jobs",
        &[],
        opened.to_string().into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
}

/// Repositories stay under the operator's root, fetches name configured remotes,
/// failures keep transport details out of the job ledger, and two remotes with their
/// own definitions both run (Sol 3, 4, 15 and 16).
#[tokio::test]
async fn repository_policy_diagnostics_and_two_definitions() {
    let srv = server();
    let a = Source::new(srv.root.path(), "a", &[quad("http://example.org/a", "a")]);
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), srv.root.path().join("escape")).unwrap();
        let (s, j) = put_config(&srv.app, json!({ "origin": remote("escape") })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    }
    let (s, _) = put_config(&srv.app, json!({ "origin": remote("missing") })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // a fetch from a remote whose URL holds a credential fails without echoing it
    let sentinel = "SENTINEL-c4f1e";
    let st = std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "up",
            &format!("https://user:{sentinel}@127.0.0.1:9/x.git"),
        ])
        .current_dir(&a.repo)
        .status()
        .unwrap();
    assert!(st.success());
    let mut broken = remote("a");
    broken["fetchRemote"] = json!("up");
    broken["webhook"]["jobDefinition"] = json!("git-sync-up");
    let (s, j) = put_config(&srv.app, json!({ "origin": remote("a"), "up": broken })).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let head = run_git_head(&a.repo);
    let (_, _, loc_a) = push(&srv.app, "origin", &head, "a1").await;
    let (_, _, loc_up) = push(&srv.app, "up", &head, "up1").await;
    spawn(&srv.state);
    let run = wait_run(&srv.app, &loc_a.unwrap()).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let run = wait_run(&srv.app, &loc_up.unwrap()).await;
    assert_eq!(run["state"], "retry-wait", "{run}");
    let text = run.to_string();
    assert!(text.contains("git fetch failed"), "{text}");
    assert!(
        !text.contains(sentinel) && !text.contains("127.0.0.1"),
        "{text}"
    );

    // a config this release cannot read is not replaced, and GET reports it
    let ds = srv.state.get("vocab").unwrap();
    let path = ds
        .dataset
        .store()
        .root()
        .unwrap()
        .join(GIT_SYNC_CONFIG_FILE);
    fs::write(&path, br#"{"formatVersion": 2, "remotes": {}}"#).unwrap();
    let (s, j) = put_config(&srv.app, json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    let (s, _, _) = call(
        &srv.app,
        "GET",
        "/api/v1/datasets/vocab/settings/git-sync",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    // and a config that would exceed the limit once saved is refused
    fs::remove_file(&path).unwrap();
    let body = |refs: usize| {
        let many: serde_json::Map<String, J> = (0..MAX_REMOTES)
            .map(|i| {
                let mut r = remote("a");
                r["allowedRefs"] = json!(
                    (0..refs)
                        .map(|k| format!("refs/heads/b{i}-{k}-{}", "x".repeat(180)))
                        .collect::<Vec<_>>()
                );
                (format!("r{i}"), r)
            })
            .collect();
        json!({"formatVersion": 1, "remotes": many})
    };
    // The most refs per remote whose compact body fits, so that only the saved,
    // indented form is over the limit.
    let refs = (1..200)
        .rev()
        .find(|&n| body(n).to_string().len() <= MAX_CONFIG_BYTES)
        .unwrap();
    let config = body(refs);
    let compact = config.to_string();
    assert!(compact.len() <= MAX_CONFIG_BYTES);
    assert!(serde_json::to_vec_pretty(&config).unwrap().len() > MAX_CONFIG_BYTES);
    let (s, j, _) = call(
        &srv.app,
        "PUT",
        "/api/v1/datasets/vocab/settings/git-sync",
        &[],
        compact.into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "{j}");
    assert_eq!(j["code"], "config-too-large", "{j}");
    assert!(!path.exists(), "a refused config is not written");
}

/// Without a configured root, no remote can be configured.
#[tokio::test]
async fn sync_is_off_without_a_root() {
    let srv = server();
    srv.state.git_sync.set_root(None);
    let (s, j) = put_config(&srv.app, json!({ "origin": remote("r") })).await;
    assert_eq!(
        (s, j["code"].clone()),
        (StatusCode::FORBIDDEN, json!("git-sync-disabled"))
    );
}

/// A writer whose grants are limited to some graphs or branches cannot trigger a
/// whole-dataset import and merge, while a full writer can (Sol 1, Opus P1-4).
#[cfg(feature = "auth")]
#[tokio::test]
async fn scoped_writers_cannot_trigger_sync() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("auth.toml");
    let hash = sparkles_runtime::auth::hash_password_with("pw", 8, 1, 1).unwrap();
    fs::write(
        &cfg,
        format!(
            r#"version = 1
[[users]]
name = "admin"
password = "{hash}"
datasets = {{ vocab = "admin" }}

[[users]]
name = "full"
password = "{hash}"
datasets = {{ vocab = "write" }}

[[users]]
name = "graphs"
password = "{hash}"
[[users.grants]]
dataset = "vocab"
level = "write"
graphs = ["urn:g:one"]

[[users]]
name = "branchy"
password = "{hash}"
[[users.grants]]
dataset = "vocab"
level = "write"
branches = ["dev"]

[[users]]
name = "mainadmin"
password = "{hash}"
[[users.grants]]
dataset = "vocab"
level = "admin"
branches = ["main"]

[[users]]
name = "other"
password = "{hash}"
datasets = {{ vocab = "write" }}
"#
        ),
    )
    .unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.auth = Some(Arc::new(
        sparkles_runtime::auth::Auth::open(&cfg, dir.path())
            .unwrap()
            .0,
    ));
    let srv = server_with(state, dir);
    let _src = Source::new(srv.root.path(), "r", &[quad("http://example.org/a", "a")]);
    let basic = |u: &str| {
        vec![(
            "authorization",
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{u}:pw"))
            ),
        )]
    };
    let body = json!({ "formatVersion": 1, "remotes": { "origin": remote("r") } }).to_string();
    let (s, j, _) = call(
        &srv.app,
        "PUT",
        "/api/v1/datasets/vocab/settings/git-sync",
        &basic("admin"),
        body.into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    for user in ["graphs", "branchy"] {
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/api/v1/datasets/vocab/git-sync/remotes/origin/sync",
            &basic(user),
            Vec::new(),
        )
        .await;
        assert!(
            s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND,
            "{user}: {s} {j}"
        );
    }
    let (s, j, loc) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/remotes/origin/sync",
        &basic("full"),
        Vec::new(),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    // Astra r2 11: the requester reads the run, and another writer does not
    let loc = loc.unwrap();
    assert!(
        loc.starts_with("/api/v1/datasets/vocab/git-sync/remotes/origin/runs/"),
        "{loc}"
    );
    let (s, run, _) = call(&srv.app, "GET", &loc, &basic("full"), Vec::new()).await;
    assert_eq!(s, StatusCode::OK, "{run}");
    assert_eq!(run["id"], j["run"], "{run}");
    let (s, _, _) = call(&srv.app, "GET", &loc, &basic("other"), Vec::new()).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(&srv.app, "GET", &loc, &basic("admin"), Vec::new()).await;
    assert_eq!(s, StatusCode::OK);
    let wrong_ref = loc.replace("ref=refs/heads/main", "ref=refs/heads/other");
    let (s, _, _) = call(&srv.app, "GET", &wrong_ref, &basic("full"), Vec::new()).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Astra r3 6: the coordinates bind an admin too, and a webhook run is no manual run
    let wrong_remote = loc.replace("/remotes/origin/", "/remotes/other/");
    for uri in [&wrong_ref, &wrong_remote] {
        let (s, j, _) = call(&srv.app, "GET", uri, &basic("admin"), Vec::new()).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {j}");
    }
    let head = run_git_head(&_src.repo);
    let (s, hook, _) = push(&srv.app, "origin", &head, "r3-admin").await;
    assert_eq!(s, StatusCode::ACCEPTED, "{hook}");
    let hook_run = format!(
        "/api/v1/datasets/vocab/git-sync/remotes/origin/runs/{}?ref=refs/heads/main",
        hook["run"].as_str().unwrap()
    );
    let (s, j, _) = call(&srv.app, "GET", &hook_run, &basic("admin"), Vec::new()).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{j}");
    // Astra r2 2: an admin of `main` alone cannot configure remotes
    let body = json!({ "formatVersion": 1, "remotes": { "origin": remote("r") } }).to_string();
    let (s, j, _) = call(
        &srv.app,
        "PUT",
        "/api/v1/datasets/vocab/settings/git-sync",
        &basic("mainadmin"),
        body.into_bytes(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
    assert_eq!(j["code"], "git-sync-needs-full-admin", "{j}");
}

/// Astra r3 3: the run's hook renews its lease before a change, checks it without
/// writing right before a change publishes, and fails both once the run is cancelled.
#[tokio::test]
async fn the_lease_hook_renews_and_checks_without_writing() {
    let srv = server();
    let _src = Source::new(srv.root.path(), "r", &[quad("http://example.org/a", "a")]);
    let (s, j) = put_config(&srv.app, json!({ "origin": remote("r") })).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let (s, j, _) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/remotes/origin/sync",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let ds = srv.state.get("vocab").unwrap().dataset.clone();
    let defs: Vec<String> = ds
        .jobs()
        .settings()
        .unwrap()
        .settings
        .definitions
        .iter()
        .filter(|(_, d)| d.kind == KIND_GIT_IMPORT)
        .map(|(n, _)| n.clone())
        .collect();
    let job = ds
        .jobs()
        .claim(&defs, &worker())
        .unwrap()
        .expect("a due run");
    let version = Arc::new(AtomicU64::new(job.version));
    let hook = lease_hook(ds.jobs(), job.run, job.token.clone(), Arc::clone(&version));
    let head = ds.store().head_commit().seq;
    (hook.0)(GitImportStage::Publish).unwrap();
    assert_eq!(
        ds.store().head_commit().seq,
        head,
        "the check writes nothing"
    );
    (hook.0)(GitImportStage::TrackingCommit).unwrap();
    assert!(version.load(Ordering::Acquire) > job.version, "renewed");
    // the import's ticker renews from a thread of its own
    let renewed = version.load(Ordering::Acquire);
    let ticker = hook.clone();
    std::thread::spawn(move || (ticker.0)(GitImportStage::Prepare))
        .join()
        .unwrap()
        .unwrap();
    assert!(
        version.load(Ordering::Acquire) > renewed,
        "renewed off the thread"
    );
    (hook.0)(GitImportStage::Publish).unwrap();
    ds.jobs().cancel(job.run, &submitter()).unwrap();
    for stage in [GitImportStage::Publish, GitImportStage::Merge] {
        let e = (hook.0)(stage).unwrap_err();
        assert_eq!(e.code(), "aborted", "{stage:?}: {e}");
    }
}

#[tokio::test]
async fn dataset_roots_are_exclusive_and_checked_again_by_the_worker() {
    let srv = server();
    let roots = &srv.state.git_sync;
    let repo = Source::new(srv.root.path(), "one/repo", &[quad("urn:a", "one")]);
    let other = Source::new(srv.root.path(), "two/private", &[quad("urn:b", "two")]);
    let mapping = |name: &str, dir: &str| format!("{name}={}", srv.root.path().join(dir).display());
    assert!(
        roots
            .set_dataset_roots(&[mapping("../vocab", "one")])
            .is_err()
    );
    assert!(
        roots
            .set_dataset_roots(&[mapping("vocab", "one"), mapping("vocab", "two")])
            .is_err()
    );
    roots.set_dataset_roots(&[mapping("other", "two")]).unwrap();
    let config = || json!({"origin": remote("repo")});
    assert_eq!(
        put_config(&srv.app, config()).await.0,
        StatusCode::FORBIDDEN
    );
    roots
        .set_dataset_roots(&[mapping("vocab", "one"), mapping("other", "two")])
        .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other.repo, srv.root.path().join("one/link")).unwrap();
    for path in [
        "link",
        "../two/private",
        "repo/./x",
        "private",
        other.repo.to_str().unwrap(),
    ] {
        assert_eq!(
            put_config(&srv.app, json!({"origin":remote(path)})).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(put_config(&srv.app, config()).await.0, StatusCode::OK);
    let (_, _, loc) = push(&srv.app, "origin", &run_git_head(&repo.repo), "a").await;
    roots.set_dataset_roots(&[mapping("other", "two")]).unwrap();
    spawn(&srv.state);
    let run = wait_run(&srv.app, &loc.unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
}

#[tokio::test]
async fn webhook_limit_is_per_remote_and_only_queued_deliveries_of_one_ref_coalesce() {
    let srv = server();
    let _src = Source::new(srv.root.path(), "repo", &[quad("urn:a", "one")]);
    let mut config = remote("repo");
    config["allowedRefs"] = json!(["main", "dev"]);
    let (status, body) =
        put_config(&srv.app, json!({"origin":config,"other":remote("repo")})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let dev = json!({"ref":"refs/heads/dev","after":"a".repeat(40)})
        .to_string()
        .into_bytes();
    let (s, _, dev_loc) = call(
        &srv.app,
        "POST",
        "/api/v1/datasets/vocab/git-sync/webhook/origin",
        &github_headers(&dev, "dev"),
        dev,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let mut locations = vec![];
    for i in 1..WEBHOOK_LIMIT {
        let (s, j, loc) = push(&srv.app, "origin", &format!("{i:040x}"), "push").await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        locations.push(loc.unwrap());
    }
    let sha = "f".repeat(40);
    let (s, j, _) = push(&srv.app, "origin", &sha, "limited").await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{j}");
    assert_eq!(j["code"], "webhook-rate-limit");
    assert_eq!(
        push(&srv.app, "other", &sha, "other").await.0,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        push(&srv.app, "origin", &format!("{:040x}", 1), "again")
            .await
            .0,
        StatusCode::OK
    );
    // The same signed delivery under a different job definition would
    // make a new run. It cannot spend the original receipt's exemption.
    config["webhook"]["jobDefinition"] = json!("git-sync-other");
    let (status, body) = put_config(&srv.app, json!({"origin":config})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body, _) = push(&srv.app, "origin", &format!("{:040x}", 1), "again").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let latest = locations.pop().unwrap();
    for loc in locations {
        assert_eq!(
            call(&srv.app, "GET", &loc, &[], vec![]).await.1["state"],
            "cancelled"
        );
    }
    for loc in [latest, dev_loc.unwrap()] {
        assert_eq!(
            call(&srv.app, "GET", &loc, &[], vec![]).await.1["state"],
            "queued"
        );
    }
}
