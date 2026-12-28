//! Backup repository routes (`/api/v1/server/backups/repositories`, `/api/v1/datasets/{ds}/backups`,
//! `/api/v1/server/backups/policies`).

use super::*;

#[tokio::test]
async fn backup_routes_are_registered() {
    let s = server();
    for (method, path) in [
        ("GET", "/api/v1/server/backups/repositories"),
        ("POST", "/api/v1/server/backups/repositories"),
        ("GET", "/api/v1/server/backups/repositories/local"),
        ("PUT", "/api/v1/server/backups/repositories/local"),
        ("DELETE", "/api/v1/server/backups/repositories/local"),
        ("POST", "/api/v1/server/backups/repositories/local/test"),
        ("POST", "/api/v1/server/backups/repositories/local/verify"),
        ("GET", "/api/v1/server/backups/repositories/local/backups"),
        ("POST", "/api/v1/server/backups/repositories/local/gc"),
        ("GET", "/api/v1/server/backups/repositories/local/locks"),
        (
            "DELETE",
            "/api/v1/server/backups/repositories/local/locks/x",
        ),
        ("GET", "/api/v1/datasets/ds/backups"),
        ("POST", "/api/v1/datasets/ds/backups"),
        ("GET", "/api/v1/datasets/ds/backups/local/b1"),
        ("DELETE", "/api/v1/datasets/ds/backups/local/b1"),
        ("POST", "/api/v1/datasets/ds/backups/local/b1/restore"),
        ("POST", "/api/v1/datasets/ds/backups/local/b1/verify"),
        ("GET", "/api/v1/server/backups/policies"),
        ("POST", "/api/v1/server/backups/policies"),
        ("POST", "/api/v1/server/backups/policies/preview"),
        ("GET", "/api/v1/server/backups/policies/nightly"),
        ("PUT", "/api/v1/server/backups/policies/nightly"),
        ("DELETE", "/api/v1/server/backups/policies/nightly"),
        ("POST", "/api/v1/server/backups/policies/nightly/run"),
        ("POST", "/api/v1/server/backups/policies/nightly/retention"),
        ("GET", "/api/v1/server/backups/policies/nightly/runs"),
    ] {
        let r = send(
            &s.app,
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_IMPLEMENTED, "{method} {path}");
        let j = r.json();
        assert_eq!(j["code"], "not-implemented", "{method} {path}: {j}");
        assert!(j["error"].is_string() && j["requestId"].is_string(), "{j}");
    }
}
