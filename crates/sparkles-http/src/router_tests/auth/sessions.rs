//! UI sessions: password and token logins, the CSRF synchronizer, logout, tampered
//! cookies, persistence and key rotation.

use super::tokens::mint_as;
use super::*;

async fn login(s: &AuthServer, body: &str, origin: &str) -> R {
    call(
        &s.app,
        "POST",
        "/api/v1/auth/login",
        &[("content-type", "application/json"), ("origin", origin)],
        body,
    )
    .await
}

#[tokio::test]
async fn password_login_and_session_csrf() {
    let s = auth_server();
    let r = login(
        &s,
        r#"{"user":"bob","password":"bob-pw"}"#,
        "http://localhost:3030",
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let set = r.set_cookie("sparkles_session").unwrap();
    // http://localhost: no __Host- prefix and no Secure (development)
    assert!(set.starts_with("sparkles_session="), "{set}");
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax") && set.contains("Path=/"));
    assert!(
        set.contains("Max-Age=43200") && !set.contains("Secure"),
        "{set}"
    );
    let cookie = r.cookie("sparkles_session").unwrap();
    let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
        .await
        .json();
    assert_eq!(who["principal"]["name"], "bob");
    assert_eq!(who["method"], "session");
    assert_eq!(who["logout"], true);
    let csrf = who["csrfToken"].as_str().unwrap().to_string();

    let upd = |extra: Vec<(&'static str, String)>| {
        let app = s.app.clone();
        let cookie = cookie.clone();
        async move {
            let mut h: Vec<(&str, &str)> = vec![
                ("cookie", &cookie),
                ("content-type", "application/sparql-update"),
            ];
            for (k, v) in &extra {
                h.push((k, v));
            }
            call(&app, "POST", "/wiki/update", &h, INSERT).await
        }
    };
    let none = upd(vec![]).await;
    assert_eq!(none.status, StatusCode::FORBIDDEN);
    assert_eq!(none.json()["error"], "CSRF token missing or invalid");
    let wrong = upd(vec![("x-sparkles-csrf", "x".repeat(43))]).await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let ok = upd(vec![("x-sparkles-csrf", csrf.clone())]).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    // reads need no CSRF token
    let q = call(
        &s.app,
        "GET",
        &format!("/wiki{ASK}"),
        &[("cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(q.status, StatusCode::OK);
    assert!(metric(&s.app, "sparkles_auth_denied_total{kind=\"csrf\"}").await >= 2);
    assert!(
        metric(
            &s.app,
            "sparkles_auth_logins_total{method=\"password\",result=\"ok\"}"
        )
        .await
            >= 1
    );

    // logout ends the session and clears the cookie
    let lo = call(
        &s.app,
        "POST",
        "/api/v1/auth/logout",
        &[("cookie", &cookie), ("x-sparkles-csrf", &csrf)],
        "",
    )
    .await;
    assert_eq!(lo.status, StatusCode::OK);
    assert_eq!(lo.json()["redirect"], J::Null);
    assert!(
        lo.set_cookie("sparkles_session")
            .unwrap()
            .contains("Max-Age=0")
    );
    let after = call(
        &s.app,
        "GET",
        &format!("/wiki{ASK}"),
        &[("cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    // the stale cookie is cleared on the way
    assert!(
        after
            .set_cookie("sparkles_session")
            .unwrap()
            .contains("Max-Age=0")
    );
}

/// A logout whose session removal cannot be stored says so, since the stored session
/// would be live again after a restart.
#[tokio::test]
async fn a_logout_that_cannot_be_stored_is_an_error() {
    let s = auth_server();
    let r = login(
        &s,
        r#"{"user":"bob","password":"bob-pw"}"#,
        "http://localhost:3030",
    )
    .await;
    let cookie = r.cookie("sparkles_session").unwrap();
    let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
        .await
        .json();
    let csrf = who["csrfToken"].as_str().unwrap().to_string();
    let file = walkdir_find(s.dir.path(), "sessions.json").expect("no session file");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir_all(file.join("x")).unwrap();
    let lo = call(
        &s.app,
        "POST",
        "/api/v1/auth/logout",
        &[("cookie", &cookie), ("x-sparkles-csrf", &csrf)],
        "",
    )
    .await;
    assert_eq!(
        lo.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        lo.text()
    );
    assert_eq!(lo.json()["error"], "cannot store the logout");
    // the browser forgets the cookie, and this server refuses it
    assert!(
        lo.set_cookie("sparkles_session")
            .unwrap()
            .contains("Max-Age=0")
    );
    let after = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "").await;
    assert_ne!(after.json()["principal"]["name"], "bob", "{}", after.text());
}

/// The file `name` under `dir`.
fn walkdir_find(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir).unwrap().flatten().find_map(|e| {
        let p = e.path();
        if p.is_dir() {
            walkdir_find(&p, name)
        } else {
            (e.file_name() == name).then_some(p)
        }
    })
}

#[tokio::test]
async fn login_failures_and_login_csrf() {
    let s = auth_server();
    let wrong = login(
        &s,
        r#"{"user":"bob","password":"nope"}"#,
        "http://localhost:3030",
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(wrong.set_cookie("sparkles_session").is_none());
    let cross = login(
        &s,
        r#"{"user":"bob","password":"bob-pw"}"#,
        "https://evil.example",
    )
    .await;
    assert_eq!(cross.status, StatusCode::FORBIDDEN);
    assert_eq!(cross.json()["error"], "cross-origin request refused");
    let bad = login(&s, r#"{"nothing":1}"#, "http://localhost:3030").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}

/// The fixture server with `[session] token_login = true`.
fn token_login_server() -> AuthServer {
    build(Fixture {
        extra: "[session]\ntoken_login = true\n".into(),
        ..Default::default()
    })
}

#[tokio::test]
async fn token_login_is_off_unless_configured() {
    let s = auth_server();
    let config = get_as(&s.app, "/api/v1/auth/config", None).await.json();
    assert_eq!(config["methods"], serde_json::json!(["password"]));
    // a valid minted token opens no session
    let m = mint_as(&s.app, &[("authorization", &b("bob"))], r#"{"name":"ui"}"#).await;
    let token = m.json()["token"].as_str().unwrap().to_string();
    let r = login(
        &s,
        &format!(r#"{{"token":"{token}"}}"#),
        "http://localhost:3030",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(r.set_cookie("sparkles_session").is_none());
    // the token still authenticates API requests
    let who = get_as(&s.app, "/api/v1/auth/me", Some(&bearer(&token))).await;
    assert_eq!(who.json()["principal"]["kind"], "token");
    // turned on, the login page offers it, and a static token is still refused
    let s = token_login_server();
    let config = get_as(&s.app, "/api/v1/auth/config", None).await.json();
    assert_eq!(config["methods"], serde_json::json!(["token", "password"]));
    let stat = login(
        &s,
        &format!(r#"{{"token":"{}"}}"#, t_prom()),
        "http://localhost:3030",
    )
    .await;
    assert_eq!(stat.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn token_login_dies_with_its_token() {
    let s = token_login_server();
    let m = mint_as(
        &s.app,
        &[("authorization", &b("bob"))],
        r#"{"name":"ui","datasets":{"wiki":"read"},"expiresIn":"1h"}"#,
    )
    .await;
    let token = m.json()["token"].as_str().unwrap().to_string();
    let id = m.json()["id"].as_str().unwrap().to_string();
    let r = login(
        &s,
        &format!(r#"{{"token":"{token}"}}"#),
        "http://localhost:3030",
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    // the session ends no later than the token (a second may pass between the two)
    let set = r.set_cookie("sparkles_session").unwrap();
    let max_age: u64 = set
        .split(';')
        .find_map(|a| a.trim().strip_prefix("Max-Age="))
        .and_then(|v| v.parse().ok())
        .unwrap();
    assert!((3590..=3600).contains(&max_age), "{set}");
    let cookie = r.cookie("sparkles_session").unwrap();
    let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
        .await
        .json();
    assert_eq!(who["principal"]["kind"], "token");
    assert_eq!(who["principal"]["name"], id.as_str());
    assert_eq!(who["datasets"], serde_json::json!({ "wiki": "read" }));
    let del = call(
        &s.app,
        "DELETE",
        &format!("/api/v1/auth/tokens/{id}"),
        &[("authorization", &b("bob"))],
        "",
    )
    .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT);
    let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
        .await
        .json();
    assert_eq!(who["principal"]["kind"], "anonymous");
}

#[tokio::test]
async fn tampered_cookies_are_anonymous() {
    let s = auth_server();
    let (cookie, _) = password_session(&s, "bob").await;
    let (name, value) = cookie.split_once('=').unwrap();
    let (id, _sig) = value.rsplit_once('.').unwrap();
    let forged = format!("{name}={id}.{}", "A".repeat(43));
    let r = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &forged)], "").await;
    assert_eq!(r.json()["principal"]["kind"], "anonymous");
    assert!(
        r.set_cookie("sparkles_session")
            .unwrap()
            .contains("Max-Age=0")
    );
    // public data stays readable with a stale cookie
    let p = call(
        &s.app,
        "GET",
        &format!("/public{ASK}"),
        &[("cookie", &forged)],
        "",
    )
    .await;
    assert_eq!(p.status, StatusCode::OK);
}

#[tokio::test]
async fn sessions_survive_restarts_until_the_key_changes() {
    let s = auth_server();
    let (cookie, _) = password_session(&s, "bob").await;
    let raw = cookie
        .split_once('=')
        .unwrap()
        .1
        .rsplit_once('.')
        .unwrap()
        .0
        .to_string();
    let file = std::fs::read_to_string(s.dir.path().join("auth/sessions.json")).unwrap();
    assert!(!file.contains(&raw));
    assert_eq!(
        serde_json::from_str::<J>(&file).unwrap()["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let s = s.restart();
    let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
        .await
        .json();
    assert_eq!(who["principal"]["name"], "bob");
    std::fs::remove_file(s.dir.path().join("auth/session.key")).unwrap();
    let s = s.restart();
    let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
        .await
        .json();
    assert_eq!(who["principal"]["kind"], "anonymous");
}

#[tokio::test]
async fn sessions_follow_the_policy() {
    let s = auth_server();
    let (cookie, _) = password_session(&s, "bob").await;
    let r = call(
        &s.app,
        "GET",
        &format!("/wiki{ASK}"),
        &[("cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    s.write_config(&Fixture {
        bob_wiki: false,
        ..Default::default()
    });
    s.auth().reload().unwrap();
    let r = call(
        &s.app,
        "GET",
        &format!("/wiki{ASK}"),
        &[("cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn one_owner_cannot_log_everyone_out() {
    use sparkles_runtime::auth::MAX_SESSIONS_PER_OWNER;
    let s = token_login_server();
    let (alice, _) = password_session(&s, "alice").await;
    // bob mints one token and signs in with it over and over
    let m = mint_as(&s.app, &[("authorization", &b("bob"))], r#"{"name":"ui"}"#).await;
    let token = m.json()["token"].as_str().unwrap().to_string();
    let body = format!(r#"{{"token":"{token}"}}"#);
    let mut cookies = Vec::new();
    for _ in 0..MAX_SESSIONS_PER_OWNER + 5 {
        let r = login(&s, &body, "http://localhost:3030").await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        cookies.push(r.cookie("sparkles_session").unwrap());
    }
    let kind = |cookie: String| {
        let app = s.app.clone();
        async move {
            let who = call(&app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
                .await
                .json();
            who["principal"]["kind"].as_str().unwrap().to_string()
        }
    };
    // his own oldest sessions ended, alice's did not
    assert_eq!(kind(cookies[0].clone()).await, "anonymous");
    assert_eq!(kind(cookies[4].clone()).await, "anonymous");
    assert_eq!(kind(cookies[5].clone()).await, "token");
    assert_eq!(kind(cookies.last().unwrap().clone()).await, "token");
    assert_eq!(kind(alice).await, "user");
    let now = s.auth().now();
    assert_eq!(s.auth().sessions.active(now), MAX_SESSIONS_PER_OWNER + 1);
}

/// A summary read with `imports=fetch` commits the imports it fetches, so it passes the
/// origin and synchronizer-token gates as a write does, and needs admin access (spec C09
/// §5.3, roadmap item 559). A plain read stays free of both.
#[cfg(feature = "ontology")]
#[tokio::test]
async fn an_ontology_read_that_fetches_imports_passes_the_write_gates() {
    let s = auth_server();
    let session = |user: &'static str| {
        let s = &s;
        async move {
            let body = format!(r#"{{"user":"{user}","password":"{user}-pw"}}"#);
            let r = login(s, &body, "http://localhost:3030").await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
            let cookie = r.cookie("sparkles_session").unwrap();
            let who = call(&s.app, "GET", "/api/v1/auth/me", &[("cookie", &cookie)], "")
                .await
                .json();
            (cookie, who["csrfToken"].as_str().unwrap().to_string())
        }
    };
    let (cookie, csrf) = session("carol").await;
    let fetch = "/api/v1/datasets/wiki/ontology?imports=fetch";
    // a plain read needs no token
    let r = call(
        &s.app,
        "GET",
        "/api/v1/datasets/wiki/ontology",
        &[("cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a fetching read without the token is refused, also when the parameter repeats or
    // is percent-encoded, which the gate decodes as the handler does
    for uri in [
        fetch,
        "/api/v1/datasets/wiki/ontology?imports=dataset&imports=fetch",
        "/api/v1/datasets/wiki/ontology?imports=fe%74ch",
        "/api/v1/datasets/wiki/ontology?%69mports=fetch",
    ] {
        let r = call(&s.app, "GET", uri, &[("cookie", &cookie)], "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}: {}", r.text());
        assert_eq!(r.json()["error"], "CSRF token missing or invalid");
    }
    // another case is no fetch at all, and the handler refuses it
    for uri in [
        "/api/v1/datasets/wiki/ontology?imports=FETCH",
        "/api/v1/datasets/wiki/ontology?imports=Fetch",
    ] {
        let r = call(&s.app, "GET", uri, &[("cookie", &cookie)], "").await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{uri}: {}", r.text());
    }
    // from another site it is refused even with the token
    let r = call(
        &s.app,
        "GET",
        fetch,
        &[
            ("cookie", &cookie),
            ("x-sparkles-csrf", &csrf),
            ("origin", "https://evil.example"),
        ],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["error"], "cross-origin request refused");
    // the server's own page with the token reads, fetching what is missing
    let r = call(
        &s.app,
        "GET",
        fetch,
        &[("cookie", &cookie), ("x-sparkles-csrf", &csrf)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["fetchedImports"], json!([]));
    // a HEAD never fetches
    let r = call(
        &s.app,
        "HEAD",
        fetch,
        &[("cookie", &cookie), ("x-sparkles-csrf", &csrf)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // the fetching check is a POST, which both gates cover
    let r = call(
        &s.app,
        "POST",
        "/api/v1/datasets/wiki/ontology/check",
        &[("cookie", &cookie), ("content-type", "application/json")],
        r#"{"imports":"fetch"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["error"], "CSRF token missing or invalid");
    // a writer without admin access cannot fetch, with or without the token
    let (cookie, csrf) = session("bob").await;
    for uri in [fetch, "/api/v1/datasets/wiki/ontology?imports=fe%74ch"] {
        let r = call(
            &s.app,
            "GET",
            uri,
            &[("cookie", &cookie), ("x-sparkles-csrf", &csrf)],
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}: {}", r.text());
    }
}
