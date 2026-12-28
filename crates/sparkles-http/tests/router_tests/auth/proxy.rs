//! Trusted-header authentication behind a forward-auth proxy.

use super::*;

const PROXY: &str = r#"
[proxy]
preset = "authelia"
trusted = ["127.0.0.1/32", "unix"]
logout_url = "https://auth.example.org/logout"
"#;

fn proxy_server() -> AuthServer {
    build_extra(PROXY)
}

fn trusted() -> Peer {
    Peer::Tcp("127.0.0.1:40000".parse().unwrap())
}

const DAVE: [(&str, &str); 2] = [
    ("remote-user", "dave"),
    ("remote-groups", "sparkles,kg-editors"),
];

#[tokio::test]
async fn trusted_peer_headers_authenticate() {
    let s = proxy_server();
    let who = call_from(&s.app, trusted(), "GET", "/api/v1/auth/me", &DAVE, "").await;
    assert_eq!(who.status, StatusCode::OK);
    let w = who.json();
    assert_eq!(w["principal"]["kind"], "proxy");
    assert_eq!(w["principal"]["name"], "dave");
    assert_eq!(w["method"], "proxy");
    assert_eq!(w["datasets"]["wiki"], "write");
    assert_eq!(w["logout"], true);
    let csrf = w["csrfToken"].as_str().unwrap().to_string();

    let mut h = DAVE.to_vec();
    h.push(("content-type", "application/sparql-update"));
    let before = head(&s.state, "wiki");
    let no_csrf = call_from(&s.app, trusted(), "POST", "/wiki/update", &h, INSERT).await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    assert_eq!(no_csrf.json()["error"], "CSRF token missing or invalid");
    assert_eq!(head(&s.state, "wiki"), before);
    h.push(("x-sparkles-csrf", &csrf));
    let ok = call_from(&s.app, trusted(), "POST", "/wiki/update", &h, INSERT).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());

    // logout answers the proxy's logout page
    let lo = call_from(
        &s.app,
        trusted(),
        "POST",
        "/api/v1/auth/logout",
        &[
            ("remote-user", "dave"),
            ("remote-groups", "sparkles"),
            ("x-sparkles-csrf", &csrf),
        ],
        "",
    )
    .await;
    assert_eq!(lo.json()["redirect"], "https://auth.example.org/logout");
}

#[tokio::test]
async fn untrusted_peers_are_ignored() {
    let s = proxy_server();
    let r = call(&s.app, "GET", &format!("/wiki{ASK}"), &DAVE, "").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let who = call(&s.app, "GET", "/api/v1/auth/me", &DAVE, "")
        .await
        .json();
    assert_eq!(who["principal"]["kind"], "anonymous");
    assert!(metric(&s.app, "sparkles_auth_untrusted_proxy_headers_total").await >= 2);
    let unix = call_from(&s.app, Peer::Unix, "GET", "/api/v1/auth/me", &DAVE, "")
        .await
        .json();
    assert_eq!(unix["principal"]["kind"], "proxy");
    // a request without a known peer is never trusted
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/auth/me")
                .header("remote-user", "dave")
                .header("remote-groups", "sparkles")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let j: J = serde_json::from_slice(&body).unwrap();
    assert_eq!(j["principal"]["kind"], "anonymous");
}

#[tokio::test]
async fn admission_and_precedence() {
    let s = proxy_server();
    let outsider = [("remote-user", "eve"), ("remote-groups", "kg-editors")];
    let r = call_from(
        &s.app,
        trusted(),
        "GET",
        &format!("/wiki{ASK}"),
        &outsider,
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["error"], "user not allowed");
    // public routes stay reachable
    let ping = call_from(&s.app, trusted(), "GET", "/$/ping", &outsider, "").await;
    assert_eq!(ping.status, StatusCode::OK);
    // Authorization wins over proxy headers
    let mut h = DAVE.to_vec();
    let bob = b("bob");
    h.push(("authorization", &bob));
    let who = call_from(&s.app, trusted(), "GET", "/api/v1/auth/me", &h, "")
        .await
        .json();
    assert_eq!(who["principal"]["name"], "bob");
    assert_eq!(who["principal"]["kind"], "user");
    // a user header that is not visible ASCII is ignored
    let odd = [("remote-user", "a b"), ("remote-groups", "sparkles")];
    let who = call_from(&s.app, trusted(), "GET", "/api/v1/auth/me", &odd, "")
        .await
        .json();
    assert_eq!(who["principal"]["kind"], "anonymous");
}

/// The proxies that name the user also name the scheme, without a rate limit's list.
#[tokio::test]
async fn trusted_proxies_name_the_scheme() {
    use sparkles_runtime::{auth::trusted_proxy, ratelimit::PeerAddr};
    let s = proxy_server();
    let trusts = |ip: &str| trusted_proxy(&s.state, PeerAddr::Ip(ip.parse().unwrap()));
    assert!(trusts("127.0.0.1"));
    assert!(!trusts("127.0.0.2"));
    assert!(trusted_proxy(&s.state, PeerAddr::Unix));
    let plain = build_extra("");
    assert!(!trusted_proxy(&plain.state, PeerAddr::Unix));
}

/// A server behind [`PROXY`] whose configuration has this `server.public_url`.
fn server_at(public_url: Option<&str>) -> AuthServer {
    let s = proxy_server();
    let line = format!("public_url = \"{}\"", s.fixture.public_url);
    let text = config_text(&s.fixture);
    assert!(text.contains(&line));
    let new = public_url.map_or(String::new(), |u| format!("public_url = \"{u}\""));
    std::fs::write(&s.config, text.replace(&line, &new)).unwrap();
    s.auth().reload().unwrap();
    s
}

/// Log alice in over a connection from `peer`: the `Set-Cookie` and its `name=value`.
async fn alice_logs_in(
    s: &AuthServer,
    peer: Peer,
    origin: &str,
    proto: Option<&str>,
) -> (String, String) {
    let mut h = vec![
        ("content-type", "application/json"),
        ("host", "localhost"),
        ("origin", origin),
    ];
    h.extend(proto.map(|p| ("x-forwarded-proto", p)));
    let body = r#"{"user":"alice","password":"alice-pw"}"#;
    let r = call_from(&s.app, peer, "POST", "/api/v1/auth/login", &h, body).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    (
        r.set_cookie("sparkles_session").unwrap(),
        r.cookie("sparkles_session").unwrap(),
    )
}

/// `server.public_url` decides whether a session cookie is `Secure`, and without it the
/// scheme of the connection does.
#[tokio::test]
async fn the_public_url_or_the_connection_secures_cookies() {
    let native = || Peer::Tls("127.0.0.2:1".parse().unwrap(), None);
    let (https, http) = ("https://localhost", "http://localhost");
    for (public_url, peer, proto, secure) in [
        (None, native(), None, true),
        (None, native(), Some("http"), true),
        (None, trusted(), Some("https"), true),
        (None, trusted(), Some("http"), false),
        (None, default_peer(), Some("https"), false),
        (Some(https), default_peer(), None, true),
        (Some(https), trusted(), Some("http"), true),
        (Some(http), native(), None, false),
        (Some(http), trusted(), Some("https"), false),
    ] {
        let case = format!("{public_url:?} {peer:?} {proto:?}");
        let s = server_at(public_url);
        let origin = public_url.unwrap_or(if secure { https } else { http });
        let (set, cookie) = alice_logs_in(&s, peer.clone(), origin, proto).await;
        assert_eq!(set.starts_with("__Host-"), secure, "{case}: {set}");
        assert_eq!(set.contains("; Secure"), secure, "{case}: {set}");
        // the same connection finds the cookie again
        let mut h = vec![("host", "localhost"), ("cookie", cookie.as_str())];
        h.extend(proto.map(|p| ("x-forwarded-proto", p)));
        let who = call_from(&s.app, peer, "GET", "/api/v1/auth/me", &h, "").await;
        assert_eq!(who.json()["principal"]["name"], "alice", "{case}");
    }
}

/// The `--metrics-addr` listener settles the scheme before it looks for a session cookie,
/// whose name depends on the scheme, as the main listener does.
#[tokio::test]
async fn the_metrics_listener_settles_the_scheme() {
    let s = server_at(None);
    let (https, http) = ("https://localhost", "http://localhost");
    let (_, secure) = alice_logs_in(&s, trusted(), https, Some("https")).await;
    let (_, plain) = alice_logs_in(&s, default_peer(), http, None).await;
    assert!(secure.starts_with("__Host-") && plain.starts_with("sparkles_session="));
    let metrics = sparkles_runtime::obs::metrics_router(s.state.clone());
    let (ok, refused) = (StatusCode::OK, StatusCode::UNAUTHORIZED);
    for (listener, app) in [("main", &s.app), ("metrics", &metrics)] {
        for (peer, proto, cookie, status) in [
            (trusted(), "https", &secure, ok),
            // the proxy's word follows the client's
            (trusted(), "http, https", &secure, ok),
            (trusted(), "https, http", &secure, refused),
            // a client that names the scheme itself is not believed
            (default_peer(), "https", &secure, refused),
            (default_peer(), "https", &plain, ok),
        ] {
            let case = format!("{listener} {peer:?} {proto} {cookie}");
            let h = [
                ("host", "localhost"),
                ("x-forwarded-proto", proto),
                ("cookie", cookie.as_str()),
            ];
            let r = call_from(app, peer, "GET", "/$/metrics", &h, "").await;
            assert_eq!(r.status, status, "{case}");
        }
    }
}

#[test]
fn proxy_configuration_errors_and_warnings() {
    use sparkles_runtime::auth::config::FileConfig;
    let base = config_text(&Fixture::default());
    let with = |p: &str| format!("{base}\n[proxy]\npreset = \"authelia\"\ntrusted = [{p}]\n");
    let e = FileConfig::parse(&with("\"0.0.0.0/0\"")).unwrap_err();
    assert!(e.to_string().contains("every address"), "{e}");
    let e = FileConfig::parse(&with("\"::/0\"")).unwrap_err();
    assert!(e.to_string().contains("every address"), "{e}");
    let e = FileConfig::parse(&with("\"not-a-cidr\"")).unwrap_err();
    assert!(e.to_string().contains("CIDR"), "{e}");
    let cfg = FileConfig::parse(&with("\"10.0.0.0/8\"")).unwrap();
    let w = cfg.warnings();
    assert!(
        w.iter()
            .any(|w| w.contains("10.0.0.0/8") && w.contains("Remote-User")),
        "{w:?}"
    );
    let e =
        FileConfig::parse(&format!("{base}\n[proxy]\ntrusted = [\"127.0.0.1\"]\n")).unwrap_err();
    assert!(e.to_string().contains("user_header"), "{e}");
}

#[tokio::test]
async fn local_proxy_headers_need_a_known_host() {
    let f = Fixture {
        extra: PROXY.into(),
        public_url: "https://sparql.example.org",
        ..Default::default()
    };
    let s = build(f.clone());
    let who = |peer: Peer, host: &'static str| {
        let app = s.app.clone();
        async move {
            let mut h = DAVE.to_vec();
            h.push(("host", host));
            call_from(&app, peer, "GET", "/api/v1/auth/me", &h, "").await
        }
    };
    // a page that rebinds its name to the server sends its own Host: refused
    let r = who(trusted(), "evil.example").await;
    assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST, "{}", r.text());
    let r = who(Peer::Unix, "evil.example:80").await;
    assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST);
    // the public URL's host, IP addresses and localhost are known
    for host in [
        "sparql.example.org",
        "SPARQL.example.org:443",
        "127.0.0.1:3030",
        "localhost:3030",
        "[::1]",
    ] {
        let r = who(trusted(), host).await;
        assert_eq!(r.status, StatusCode::OK, "{host}");
        assert_eq!(r.json()["principal"]["kind"], "proxy", "{host}");
    }
    // without identity headers any Host is answered, as with auth before
    let h = [("host", "evil.example")];
    let r = call_from(&s.app, trusted(), "GET", "/api/v1/auth/me", &h, "").await;
    assert_eq!(r.status, StatusCode::OK);
    // the startup warning: no host name of its own (no public URL, no --public-host)
    assert!(sparkles_runtime::auth::proxy_host_warning(&s.state, false).is_none());
    let without = config_text(&f).replace("public_url = \"https://sparql.example.org\"", "");
    std::fs::write(&s.config, without).unwrap();
    s.auth().reload().unwrap();
    let w = sparkles_runtime::auth::proxy_host_warning(&s.state, false).unwrap();
    assert!(w.contains("--public-host"), "{w}");
    assert!(sparkles_runtime::auth::proxy_host_warning(&s.state, true).is_none());
}
