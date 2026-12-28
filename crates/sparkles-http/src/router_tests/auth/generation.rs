//! Ordinary routes use the same pre-lookup generation handshake as managed work.

use super::*;
use sparkles_runtime::reload::Sources;

#[tokio::test]
async fn waiting_for_an_authorized_publication_keeps_probes_available() {
    use axum::routing::get;
    use tokio::time::timeout;

    let server = auth_server();
    let auth = server.auth();
    let wait = Duration::from_secs(3);
    let (entered, mut holding) = tokio::sync::mpsc::unbounded_channel();
    let slow = {
        let auth = auth.clone();
        get(move || async move {
            tokio::task::spawn_blocking(move || {
                let _hold = auth.authority_registry().begin_hold();
                let (release, finish) = std::sync::mpsc::channel();
                entered.send(release).unwrap();
                finish.recv_timeout(wait * 3).unwrap();
            })
            .await
            .unwrap();
        })
    };
    let app = crate::router_with_extra(
        server.state.clone(),
        crate::ExtraRoutes::new(Router::new().route("/", slow)),
    );
    let handler = tokio::spawn(async move { get_as(&app, "/", Some(&b("bob"))).await.status });
    let release = timeout(wait, holding.recv()).await.unwrap().unwrap();
    check_probes_during_reload(&server.state, &server.app, || release.send(()).unwrap()).await;
    assert_eq!(handler.await.unwrap(), StatusCode::OK);
}

#[tokio::test]
async fn waiting_for_settings_declarations_keeps_auth_and_probes_available() {
    use sparkles_runtime::settings;
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("auth.toml");
    let file = root.path().join("settings.json");
    std::fs::write(&config, "version = 1").unwrap();
    std::fs::write(&file, "{}").unwrap();
    let mut state = auth_test_support::default_app_state(root.path(), Default::default());
    auth_test_support::configure_auth_state(&mut state, root.path(), &config, &Fixture::default());
    settings::server::start(&mut state, Some(&file), &Default::default()).unwrap();
    assert!(state.mark_ready());
    let st = Arc::new(state);
    let app = router(st.clone());
    let declarations = st.settings.hold_evidence_declarations();
    check_probes_during_reload(&st, &app, || drop(declarations)).await;
}

#[cfg(feature = "backup")]
#[tokio::test]
async fn backup_and_peer_roster_wait_for_both_publication_fences() {
    use sparkles_runtime::{backup::BackupState, settings};
    use std::fs;
    use tokio::time::timeout;

    for block_declarations in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let config = root.path().join("auth.toml");
        let file = root.path().join("settings.json");
        let backup = root.path().join("backup.toml");
        let replication = root.path().join("replication.toml");
        let fixture = Fixture::default();
        let policy = config_text(&fixture);
        fs::write(&config, &policy).unwrap();
        fs::write(&file, "{}").unwrap();
        fs::write(&backup, "version = 1").unwrap();
        let mut state = auth_test_support::default_app_state(&data, Default::default());
        auth_test_support::configure_auth_state(&mut state, &data, &config, &fixture);
        settings::server::start(&mut state, Some(&file), &Default::default()).unwrap();
        state.backup = Some(Arc::new(
            BackupState::new(&data, Some(backup.clone()), 1).unwrap(),
        ));
        assert!(state.mark_ready());
        let st = Arc::new(state);
        let app = router(st.clone());
        let auth = st.auth.as_ref().unwrap();
        let registry = &st.backup.as_ref().unwrap().registry;

        // The new generation adds a repository and peer and revokes Alice's
        // admin grant. Her old grant must never reveal the new repository.
        fs::write(config, policy.replace("server-admin", "metrics")).unwrap();
        fs::write(
            backup,
            "version = 1\n[repositories.next]\ntype = 's3'\nbucket = 'b'\nreadonly = true\n",
        )
        .unwrap();
        let spki = "ab".repeat(32);
        fs::write(
            replication.as_path(),
            format!(
                "[[peers]]\nnode_id = 'incoming'\nrole = 'replica'\nleaf_spki_sha256 = '{spki}'\n"
            ),
        )
        .unwrap();
        let mut src = Sources::default();
        src.replication.config_file = Some(replication);
        let declarations = block_declarations.then(|| st.settings.hold_evidence_declarations());
        let hold = (!block_declarations).then(|| auth.authority_registry().begin_hold());
        let reload = blocked_reload(&st, src).await;
        let wait = Duration::from_secs(3);
        let alice = b("alice");
        let path = "/api/v1/server/backups/repositories/next";
        let response = timeout(wait, get_as(&app, path, Some(&alice)))
            .await
            .unwrap();
        assert_eq!(
            response.status,
            StatusCode::NOT_FOUND,
            "{}",
            response.text()
        );
        assert!(registry.view("next").is_err());
        assert!(st.replication.peers.lookup(&spki).is_none());
        assert!(st.replication.config.load().peers.is_empty());
        drop(hold);
        drop(declarations);
        assert_eq!(timeout(wait, reload).await.unwrap().unwrap().unwrap(), 1);
        assert!(registry.view("next").is_ok());
        assert!(st.replication.peers.lookup(&spki).is_some());
        assert_eq!(st.replication.config.load().peers.len(), 1);
        assert_eq!(
            get_as(&app, path, Some(&alice)).await.status,
            StatusCode::FORBIDDEN
        );
    }
}

#[cfg(feature = "backup")]
mod backup_reload {
    use super::*;
    use sparkles_runtime::backup::{BackupState, config::ConfigFile};
    use tokio::time::timeout;

    const BASE: &str = "version = 1\n[repositories.local]\ntype = 'fs'\npath = '/srv/local'\n";
    const POLICY: &str = "[policies.nightly]\nrepository = 'local'\nschedule = '30 2 * * *'\n";
    const BODY: &str = r#"{"name":"nightly","repository":"local","schedule":"0 3 * * *"}"#;
    const PATH: &str = "/api/v1/server/backups/policies";

    fn server() -> AuthServer {
        AuthServer::build(Fixture::default(), |dir, config, fixture| {
            auth_test_support::open_state_with(
                dir,
                config,
                fixture,
                |d| auth_test_support::default_app_state(d, Default::default()),
                |state, _| {
                    let path = dir.join("backup.toml");
                    std::fs::write(&path, BASE).unwrap();
                    state.backup = Some(Arc::new(BackupState::new(dir, Some(path), 1).unwrap()));
                },
                router,
            )
        })
    }

    #[tokio::test]
    async fn concurrent_policy_creation_waits_for_staged_registry_without_blocking_reads() {
        let s = server();
        let registry = s.state.backup.as_ref().unwrap().registry.clone();
        let file = ConfigFile::parse(&format!("{BASE}{POLICY}")).unwrap();
        let (ready, staged) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let wait = Duration::from_secs(3);
        let publish = tokio::task::spawn_blocking(move || {
            let apply = registry.stage_configured(&file).unwrap();
            ready.send(()).unwrap();
            resume.recv_timeout(wait * 3).unwrap();
            apply();
        });
        timeout(wait, staged).await.unwrap().unwrap();

        // A policy writer must wait outside both maps. The old repository
        // remains readable while the publisher waits for authority.
        use sparkles_runtime::http::probe::{CURRENT, Gate, Probe};
        let gate = Arc::new(Gate::default());
        let probe = Probe {
            blocking: Some(gate.clone()),
            ..Default::default()
        };
        let app = s.app.clone();
        let create = tokio::spawn(CURRENT.scope(probe, async move {
            post_json_user(&app, "alice", PATH, BODY).await
        }));
        timeout(wait, gate.entered.notified()).await.unwrap();
        gate.release();
        assert!(
            timeout(Duration::from_millis(100), gate.done.notified())
                .await
                .is_err()
        );
        let old = timeout(
            wait,
            get_as(
                &s.app,
                "/api/v1/server/backups/repositories/local",
                Some(&b("alice")),
            ),
        )
        .await
        .unwrap();
        assert_eq!(old.status, StatusCode::OK, "{}", old.text());
        assert_eq!(old.json()["policies"], serde_json::json!([]));
        release.send(()).unwrap();
        timeout(wait, publish).await.unwrap().unwrap();
        let result = timeout(wait, create).await.unwrap().unwrap();
        assert_eq!(result.status, StatusCode::CONFLICT, "{}", result.text());
        assert_eq!(result.err()["code"], "policy-exists");
        let new = get_as(
            &s.app,
            "/api/v1/server/backups/repositories/local",
            Some(&b("alice")),
        )
        .await;
        assert_eq!(new.json()["policies"], serde_json::json!(["nightly"]));
    }

    #[tokio::test]
    async fn rejected_registry_conflict_preserves_authority_and_open_change_feed() {
        let s = server();
        let created = post_json_user(&s.app, "alice", PATH, BODY).await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
        let after = head(&s.state, "wiki");
        let mut feed = open_stream(
            &s,
            &format!("/api/v1/datasets/wiki/change-feed?after={after}"),
            &[("authorization", &b("bob"))],
        )
        .await;
        let epoch = s.state.access_epoch();
        s.write_config(&Fixture {
            bob_wiki: false,
            ..s.fixture.clone()
        });
        let path = s.dir.path().join("backup.toml");
        std::fs::write(&path, format!("{BASE}{POLICY}")).unwrap();
        let src = Arc::new(Sources::default());
        let error = src.clone().reload(s.state.clone()).await.unwrap_err();
        assert!(
            error.to_string().contains("invalid backup registry"),
            "{error}"
        );
        assert_eq!(s.state.access_epoch(), epoch);
        let result = update_as(&s.app, "wiki", &b("alice"), &insert(1)).await;
        assert_eq!(result.status, StatusCode::OK, "{}", result.text());
        let (event, data) = next_event(&mut feed, &mut String::new()).await;
        assert_eq!(event, "commit", "{data}");

        std::fs::write(path, BASE).unwrap();
        assert_eq!(src.reload(s.state.clone()).await.unwrap(), 1);
        assert_ne!(s.state.access_epoch(), epoch);
    }
}

async fn blocked_reload(
    st: &Arc<AppState>,
    src: Sources,
) -> tokio::task::JoinHandle<anyhow::Result<u64>> {
    use tokio::time::timeout;
    let auth = st.auth.as_ref().unwrap();
    let waiting = Arc::new(tokio::sync::Notify::new());
    let signal = waiting.clone();
    auth.hooks.lock().before_reload = Some(Box::new(move |_| signal.notify_one()));
    let wait = Duration::from_secs(3);
    let mut reload = tokio::spawn(Arc::new(src).reload(st.clone()));
    timeout(wait, waiting.notified()).await.unwrap();
    assert!(
        timeout(Duration::from_millis(100), &mut reload)
            .await
            .is_err()
    );
    reload
}

async fn check_probes_during_reload(st: &Arc<AppState>, app: &Router, release: impl FnOnce()) {
    use tokio::time::timeout;
    let reload = blocked_reload(st, Sources::default()).await;
    let wait = Duration::from_secs(3);
    for path in ["/$/ping", "/api/v1/server/ready"] {
        let response = timeout(wait, get_as(app, path, None)).await.unwrap();
        assert_eq!(
            response.status,
            StatusCode::OK,
            "{path}: {}",
            response.text()
        );
    }
    release();
    assert_eq!(timeout(wait, reload).await.unwrap().unwrap().unwrap(), 1);
}

/// A Basic authentication whose verification overlaps a reload is decided again
/// under the new policy: the old grants never reach the route, and the caller gets
/// the current answer instead of a refusal.
#[tokio::test]
async fn old_async_password_lookup_cannot_enter_an_ordinary_route_after_reload() {
    for uri in [
        "/wiki/query?query=SELECT%20(1%20AS%20%3Fx)%20WHERE%20%7B%7D",
        "/api/v1/auth/me",
    ] {
        let server = build(Fixture::default());
        let auth = server.auth();
        let hold = auth.hold_verifications();
        let app = server.app.clone();
        let pending = tokio::spawn(async move {
            call(&app, "GET", uri, &[("authorization", &b("bob"))], "").await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while auth.argon_load().1 == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("ordinary request must be queued before policy replacement");
        server.write_config(&Fixture {
            bob_wiki: false,
            ..server.fixture.clone()
        });
        auth.reload().unwrap();
        drop(hold);
        let recomputed = pending.await.unwrap();
        let current = call(&server.app, "GET", uri, &[("authorization", &b("bob"))], "").await;
        let expected = if uri == "/api/v1/auth/me" {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(current.status, expected, "{}", current.text());
        assert_eq!(
            recomputed.status,
            expected,
            "stale authentication must not reach {uri}: {}",
            recomputed.text()
        );
        if uri == "/api/v1/auth/me" {
            assert_eq!(recomputed.json()["datasets"], current.json()["datasets"]);
        }
    }
}

/// An open event stream of `uri` with the request headers `h`.
async fn open_stream(s: &AuthServer, uri: &str, h: &[(&str, &str)]) -> axum::body::BodyDataStream {
    let mut req = Request::get(uri)
        .header("accept", "text/event-stream")
        .extension(ConnectInfo(default_peer()));
    for (k, v) in h {
        req = req.header(*k, *v);
    }
    let res = s
        .app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{uri}");
    res.into_body().into_data_stream()
}

/// The next named event of an event stream: its type and data.
async fn next_event(body: &mut axum::body::BodyDataStream, buf: &mut String) -> (String, String) {
    use futures_util::StreamExt;
    loop {
        if let Some(end) = buf.find("\n\n") {
            let ev: String = buf.drain(..end + 2).collect();
            let field = |k: &str| {
                ev.lines()
                    .filter_map(|l| l.strip_prefix(k))
                    .map(|v| v.strip_prefix(' ').unwrap_or(v))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !field("event:").is_empty() {
                return (field("event:"), field("data:"));
            }
            continue;
        }
        let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream is open")
            .unwrap();
        buf.push_str(&String::from_utf8_lossy(&chunk));
    }
}

async fn logout(s: &AuthServer, cookie: &str, csrf: &str) {
    let r = call(
        &s.app,
        "POST",
        "/api/v1/auth/logout",
        &[("cookie", cookie), ("x-sparkles-csrf", csrf)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

fn insert(n: u32) -> String {
    format!("INSERT DATA {{ <urn:x:s{n}> <urn:x:p> {n} }}")
}

/// Signing in and out issues and revokes only that user's credentials: another
/// user's change feed and live query keep streaming, and ending the stream owner's
/// own session ends them with `access-changed`.
#[tokio::test]
async fn streams_end_only_when_their_own_credential_is_revoked() {
    let s = build(Fixture::default());
    let (bob, bob_csrf) = password_session(&s, "bob").await;
    let after = head(&s.state, "wiki");
    let feed_uri = format!("/api/v1/datasets/wiki/change-feed?after={after}");
    let mut feed = open_stream(&s, &feed_uri, &[("cookie", &bob)]).await;
    let mut feed_buf = String::new();
    let live_uri = format!(
        "/api/v1/datasets/wiki/live?query={}",
        "SELECT%20%3Fs%20WHERE%20%7B%20%3Fs%20%3Curn%3Ax%3Ap%3E%20%3Fo%20%7D"
    );
    let mut live = open_stream(&s, &live_uri, &[("cookie", &bob)]).await;
    let mut live_buf = String::new();
    assert_eq!(next_event(&mut live, &mut live_buf).await.0, "snapshot");
    // a stream of another credential, kept open across bob's logout
    let carol = b("carol");
    let mut other = open_stream(&s, &feed_uri, &[("authorization", &carol)]).await;
    let mut other_buf = String::new();

    // alice signs in and out: no right of bob's changes
    let (alice, alice_csrf) = password_session(&s, "alice").await;
    logout(&s, &alice, &alice_csrf).await;
    let r = update_as(&s.app, "wiki", &b("alice"), &insert(1)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (event, data) = next_event(&mut feed, &mut feed_buf).await;
    assert_eq!(
        event, "commit",
        "another user's logout ended the feed: {data}"
    );
    let (event, data) = next_event(&mut live, &mut live_buf).await;
    assert_eq!(
        event, "diff",
        "another user's logout ended the live query: {data}"
    );
    assert_eq!(next_event(&mut other, &mut other_buf).await.0, "commit");

    // bob's own logout ends both of his streams, and not carol's
    logout(&s, &bob, &bob_csrf).await;
    let r = update_as(&s.app, "wiki", &b("alice"), &insert(2)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (event, data) = next_event(&mut feed, &mut feed_buf).await;
    assert_eq!(event, "error", "{data}");
    assert!(data.contains("access-changed"), "{data}");
    let (event, data) = next_event(&mut live, &mut live_buf).await;
    assert_eq!(event, "error", "{data}");
    assert!(data.contains("access-changed"), "{data}");
    let (event, data) = next_event(&mut other, &mut other_buf).await;
    assert_eq!(event, "commit", "bob's logout ended carol's feed: {data}");
}

/// A Basic credential verified once stays cached while other users sign in and out.
#[tokio::test]
async fn another_users_login_does_not_reverify_cached_basic_credentials() {
    let s = build(Fixture::default());
    let ask = format!("/wiki{ASK}");
    let verified = || metric(&s.app, "sparkles_auth_password_verifications_total");
    assert_eq!(
        get_as(&s.app, &ask, Some(&b("bob"))).await.status,
        StatusCode::OK
    );
    let before = verified().await;
    let (alice, alice_csrf) = password_session(&s, "alice").await;
    assert_eq!(
        get_as(&s.app, &ask, Some(&b("bob"))).await.status,
        StatusCode::OK
    );
    logout(&s, &alice, &alice_csrf).await;
    assert_eq!(
        get_as(&s.app, &ask, Some(&b("bob"))).await.status,
        StatusCode::OK
    );
    assert_eq!(
        verified().await,
        before + 1,
        "only alice's login may verify a password"
    );
}

/// Run `revoke` once, right after the next stored credential record is copied by
/// an authentication and before that authentication is accepted.
fn revoke_after_lookup(
    s: &AuthServer,
    revoke: impl FnOnce(&sparkles_runtime::auth::Auth) + Send + 'static,
) {
    let mut revoke = Some(revoke);
    s.auth().hooks.lock().after_lookup = Some(Box::new(move |auth| {
        if let Some(r) = revoke.take() {
            r(auth);
        }
    }));
}

/// Mint a token for bob that reads wiki; its secret and id.
async fn bob_token(s: &AuthServer) -> (String, String) {
    let r = super::tokens::mint_as(
        &s.app,
        &[("authorization", &b("bob"))],
        r#"{"name":"race","datasets":{"wiki":"read"}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    (
        j["token"].as_str().unwrap().to_string(),
        j["id"].as_str().unwrap().to_string(),
    )
}

/// A token or session revoked between its lookup and the acceptance of the
/// authentication is refused, as a credential that was already revoked would be.
#[tokio::test]
async fn revocation_during_lookup_refuses_the_request() {
    let s = build(Fixture::default());
    let ask = format!("/wiki{ASK}");
    for basic_password in [false, true] {
        let (token, id) = bob_token(&s).await;
        let header = if basic_password {
            basic("bob", &token)
        } else {
            bearer(&token)
        };
        assert_eq!(
            get_as(&s.app, &ask, Some(&header)).await.status,
            StatusCode::OK
        );
        revoke_after_lookup(&s, move |auth| {
            assert_eq!(auth.tokens.remove(&[id]).unwrap(), 1);
        });
        let r = get_as(&s.app, &ask, Some(&header)).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "a token revoked during its lookup was accepted: {}",
            r.text()
        );
        s.auth().hooks.lock().after_lookup = None;
    }
    let (cookie, _) = password_session(&s, "bob").await;
    let get = |cookie: String| {
        let app = s.app.clone();
        let ask = ask.clone();
        async move { call(&app, "GET", &ask, &[("cookie", &cookie)], "").await }
    };
    assert_eq!(get(cookie.clone()).await.status, StatusCode::OK);
    // every session ends, as an expiry prune at the end of time does
    revoke_after_lookup(&s, |auth| auth.sessions.prune(i64::MAX, None).unwrap());
    let r = get(cookie).await;
    assert_eq!(
        r.status,
        StatusCode::UNAUTHORIZED,
        "a session revoked during its lookup was accepted: {}",
        r.text()
    );
}

/// A token login whose token is revoked after its session was created, before the
/// login answers, removes that session and refuses the login.
#[tokio::test]
async fn token_login_revoked_after_issuance_opens_no_session() {
    let s = build(Fixture {
        extra: "[session]\ntoken_login = true\n".into(),
        ..Default::default()
    });
    let (token, id) = bob_token(&s).await;
    let mut revoke = Some(id);
    s.auth().hooks.lock().after_issue = Some(Box::new(move |auth| {
        if let Some(id) = revoke.take() {
            assert_eq!(auth.sessions.active(auth.now()), 1, "the session exists");
            assert_eq!(auth.tokens.remove(&[id]).unwrap(), 1);
        }
    }));
    let r = call(
        &s.app,
        "POST",
        "/api/v1/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", s.fixture.public_url),
        ],
        &format!(r#"{{"token":"{token}"}}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    assert!(r.cookie("sparkles_session").is_none());
    assert_eq!(s.auth().sessions.active(s.auth().now()), 0);
}

/// A login whose verification overlaps a reload gets the session lifetime of the
/// policy it was finally verified under.
#[tokio::test]
async fn login_across_a_reload_uses_the_new_session_lifetime() {
    let s = build(Fixture::default());
    let auth = s.auth();
    let hold = auth.hold_verifications();
    let app = s.app.clone();
    let origin = s.fixture.public_url;
    let pending = tokio::spawn(async move {
        call(
            &app,
            "POST",
            "/api/v1/auth/login",
            &[("content-type", "application/json"), ("origin", origin)],
            r#"{"user":"bob","password":"bob-pw"}"#,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while auth.argon_load().1 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the login must be verifying before the reload");
    s.write_config(&Fixture {
        extra: "[session]\nttl = \"1h\"\n".into(),
        ..s.fixture.clone()
    });
    auth.reload().unwrap();
    drop(hold);
    let r = pending.await.unwrap();
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let set = r.set_cookie("sparkles_session").unwrap();
    assert!(set.contains("Max-Age=3600"), "{set}");
}

/// Authority changes that keep overlapping a request cost at most one password
/// verification for each of its attempts.
#[tokio::test]
async fn overlapping_changes_bound_the_verifications_of_one_request() {
    let s = build(Fixture::default());
    let auth = s.auth();
    auth.hooks.lock().after_verify = Some(Box::new(|auth| {
        drop(auth.hold_authority_update());
    }));
    let verified = || metric(&s.app, "sparkles_auth_password_verifications_total");
    let before = verified().await;
    let r = call(
        &s.app,
        "POST",
        "/api/v1/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", s.fixture.public_url),
        ],
        r#"{"user":"bob","password":"bob-pw"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.err()["code"], "authority-changed");
    let login = verified().await - before;
    let r = get_as(&s.app, &format!("/wiki{ASK}"), Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    let basic = verified().await - before - login;
    auth.hooks.lock().after_verify = None;
    assert_eq!(
        (login, basic),
        (
            u64::from(sparkles_runtime::auth::AUTH_ATTEMPTS),
            u64::from(sparkles_runtime::auth::AUTH_ATTEMPTS)
        )
    );
}

/// Basic credentials on a password login share the request's verification budget
/// with the login itself.
#[tokio::test]
async fn basic_headers_and_a_password_login_share_one_verification_budget() {
    let s = build(Fixture::default());
    let auth = s.auth();
    let verified = || metric(&s.app, "sparkles_auth_password_verifications_total");
    let before = verified().await;
    // Every verification overlaps an update except the third. The Basic header is
    // then accepted on the middleware's last attempt, and each verification of the
    // login body overlaps one.
    let mut n = 0;
    auth.hooks.lock().after_verify = Some(Box::new(move |auth| {
        n += 1;
        if n != 3 {
            drop(auth.hold_authority_update());
        }
    }));
    let r = call(
        &s.app,
        "POST",
        "/api/v1/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", s.fixture.public_url),
            ("authorization", &b("alice")),
        ],
        r#"{"user":"bob","password":"bob-pw"}"#,
    )
    .await;
    auth.hooks.lock().after_verify = None;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.err()["code"], "authority-changed");
    assert_eq!(
        verified().await - before,
        u64::from(sparkles_runtime::auth::AUTH_ATTEMPTS),
        "one request ran more password verifications than its attempts"
    );
    // without overlapping changes the same request signs in
    let r = call(
        &s.app,
        "POST",
        "/api/v1/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", s.fixture.public_url),
            ("authorization", &b("alice")),
        ],
        r#"{"user":"bob","password":"bob-pw"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
}

/// Open a change feed and a live query on wiki with the request headers `h`.
async fn open_both(
    s: &AuthServer,
    h: &[(&str, &str)],
) -> (
    (axum::body::BodyDataStream, String),
    (axum::body::BodyDataStream, String),
) {
    let after = head(&s.state, "wiki");
    let feed = open_stream(
        s,
        &format!("/api/v1/datasets/wiki/change-feed?after={after}"),
        h,
    )
    .await;
    let live_uri = format!(
        "/api/v1/datasets/wiki/live?query={}",
        "SELECT%20%3Fs%20WHERE%20%7B%20%3Fs%20%3Curn%3Ax%3Ap%3E%20%3Fo%20%7D"
    );
    let mut live = open_stream(s, &live_uri, h).await;
    let mut live_buf = String::new();
    assert_eq!(next_event(&mut live, &mut live_buf).await.0, "snapshot");
    ((feed, String::new()), (live, live_buf))
}

/// After the credential's expiry, the next commit ends both streams with
/// `access-changed` instead of sending it.
async fn expect_ended(
    s: &AuthServer,
    streams: &mut (
        (axum::body::BodyDataStream, String),
        (axum::body::BodyDataStream, String),
    ),
    n: u32,
) {
    let r = update_as(&s.app, "wiki", &b("alice"), &insert(n)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for (body, buf) in [&mut streams.0, &mut streams.1] {
        let (event, data) = next_event(body, buf).await;
        assert_eq!(
            event, "error",
            "an expired credential kept streaming: {data}"
        );
        assert!(data.contains("access-changed"), "{data}");
    }
}

/// Streams opened with a session end when the session reaches its absolute
/// lifetime or its idle timeout, and streams of a token end when it expires.
/// Freeze each server's auth clock before issuance to check exact boundaries.
#[tokio::test]
async fn streams_end_when_their_credential_expires() {
    // the absolute lifetime of a session: twelve hours by default
    let s = build(Fixture::default());
    s.auth().freeze_clock();
    let (cookie, _) = password_session(&s, "bob").await;
    let mut streams = open_both(&s, &[("cookie", &cookie)]).await;
    s.auth().advance(43_200);
    expect_ended(&s, &mut streams, 1).await;

    // the idle timeout of a session that a stream does not renew
    let s = build(Fixture {
        extra: "[session]\nidle_timeout = \"10m\"\n".into(),
        ..Default::default()
    });
    s.auth().freeze_clock();
    let (cookie, _) = password_session(&s, "bob").await;
    let mut streams = open_both(&s, &[("cookie", &cookie)]).await;
    s.auth().advance(600);
    expect_ended(&s, &mut streams, 2).await;

    // a minted token
    let s = build(Fixture::default());
    s.auth().freeze_clock();
    let r = super::tokens::mint_as(
        &s.app,
        &[("authorization", &b("bob"))],
        r#"{"name":"short","datasets":{"wiki":"read"},"expiresIn":"1d"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let token = bearer(r.json()["token"].as_str().unwrap());
    let mut streams = open_both(&s, &[("authorization", &token)]).await;
    s.auth().advance(86_399);
    // one second before its expiry the token still streams
    let r = update_as(&s.app, "wiki", &b("alice"), &insert(3)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        next_event(&mut streams.0.0, &mut streams.0.1).await.0,
        "commit"
    );
    assert_eq!(
        next_event(&mut streams.1.0, &mut streams.1.1).await.0,
        "diff"
    );
    s.auth().advance(1);
    expect_ended(&s, &mut streams, 4).await;
}

/// A hook that moves the auth clock `secs` forward the first time it runs, and
/// signals `ran`.
fn advance_once(secs: i64, ran: Arc<tokio::sync::Notify>) -> sparkles_runtime::auth::TestHook {
    let mut once = true;
    Box::new(move |auth| {
        if std::mem::take(&mut once) {
            auth.advance(secs);
            ran.notify_one();
        }
    })
}

/// A live query that is coalescing diffs when its session expires sends no merged
/// diff.
#[tokio::test]
async fn live_coalescing_sends_nothing_merged_after_expiry() {
    let s = build(Fixture::default());
    let (cookie, _) = password_session(&s, "bob").await;
    let q = "SELECT%20%3Fs%20WHERE%20%7B%20%3Fs%20%3Curn%3Ax%3Ap%3E%20%3Fo%20%7D";
    let mut live = open_stream(
        &s,
        &format!("/api/v1/datasets/wiki/live?query={q}&coalesceMs=60000"),
        &[("cookie", &cookie)],
    )
    .await;
    let mut buf = String::new();
    assert_eq!(next_event(&mut live, &mut buf).await.0, "snapshot");
    // the session expires while the first diff waits to be merged with more
    let ran = Arc::new(tokio::sync::Notify::new());
    s.auth().hooks.lock().coalescing = Some(advance_once(43_200, ran.clone()));
    let r = update_as(&s.app, "wiki", &b("alice"), &insert(1)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (event, data) = tokio::join!(next_event(&mut live, &mut buf), async {
        ran.notified().await;
        let r = update_as(&s.app, "wiki", &b("alice"), &insert(2)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    })
    .0;
    assert_eq!(event, "error", "a diff was merged after expiry: {data}");
    assert!(data.contains("access-changed"), "{data}");
}

/// The rest of a paged live-query snapshot is not sent after its session expires.
#[tokio::test]
async fn live_snapshot_pages_stop_at_expiry() {
    let q = "SELECT%20%3Fs%20WHERE%20%7B%20%3Fs%20%3Curn%3Ax%3Ap%3E%20%3Fo%20%7D";
    let s = build(Fixture::default());
    let rows: String = (0..10_001)
        .map(|i| format!("<urn:x:r{i}> <urn:x:p> \"{i}\" .\n"))
        .collect();
    s.state
        .get("wiki")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            rows.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let (cookie, _) = password_session(&s, "bob").await;
    let mut live = open_stream(
        &s,
        &format!("/api/v1/datasets/wiki/live?query={q}"),
        &[("cookie", &cookie)],
    )
    .await;
    let mut buf = String::new();
    let (event, data) = next_event(&mut live, &mut buf).await;
    assert_eq!(event, "snapshot");
    assert!(
        data.contains("\"more\":true"),
        "the fixture needs two pages"
    );
    s.auth().advance(43_200);
    let (event, data) = next_event(&mut live, &mut buf).await;
    assert_eq!(event, "error", "a snapshot page was sent after expiry");
    assert!(data.contains("access-changed"), "{data}");
}

/// A change feed or long poll waiting through a quiet period ends at its
/// credential's expiry by the auth clock, without a commit to wake it.
#[tokio::test]
async fn quiet_waits_end_at_expiry_by_the_auth_clock() {
    let s = build(Fixture::default());
    let (cookie, _) = password_session(&s, "bob").await;
    let after = head(&s.state, "wiki");
    let mut feed = open_stream(
        &s,
        &format!("/api/v1/datasets/wiki/change-feed?after={after}"),
        &[("cookie", &cookie)],
    )
    .await;
    let mut buf = String::new();
    let ran = Arc::new(tokio::sync::Notify::new());
    s.auth().hooks.lock().waiting = Some(advance_once(43_200, ran));
    let (event, data) = next_event(&mut feed, &mut buf).await;
    assert_eq!(event, "error", "{data}");
    assert!(data.contains("access-changed"), "{data}");

    let s = build(Fixture::default());
    let (cookie, _) = password_session(&s, "bob").await;
    let after = head(&s.state, "wiki");
    let ran = Arc::new(tokio::sync::Notify::new());
    s.auth().hooks.lock().waiting = Some(advance_once(43_200, ran));
    let r = tokio::time::timeout(
        Duration::from_secs(10),
        call(
            &s.app,
            "GET",
            &format!("/api/v1/datasets/wiki/change-feed?after={after}&wait=60"),
            &[("cookie", &cookie)],
            "",
        ),
    )
    .await
    .expect("a long poll must end at its credential's expiry");
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.err()["code"], "access-changed");
}
