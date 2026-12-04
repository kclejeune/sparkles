//! Auth and runtime-hook router tests that live in `sparkles-runtime` so auth test hooks
//! remain strictly `#[cfg(test)]`.

use super::*;
use axum::extract::ConnectInfo;
use axum::http::HeaderMap;
use base64::Engine;
use sparkles_runtime::auth::{Auth, Peer, hash_password_with, token_hash};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

mod algo_view;
mod audit;
mod branches;
mod cli_grants;
#[cfg(feature = "reasoning")]
mod derived_table_cache;
#[cfg(feature = "reasoning")]
mod explain;
#[cfg(feature = "shacl")]
mod forms;
mod generation;
#[cfg(feature = "graphql")]
mod graphql;
pub(super) mod graphs;
mod helpers;
use helpers::*;
mod idp;
mod io_profile;
mod limits;
mod oidc;
#[cfg(feature = "ontology")]
mod ontology;
mod overview;
mod paths;
mod proxy;
mod refused;
mod rename;
mod sessions;
mod startup;
mod stored_queries;
mod tasks;
mod tokens;
pub(super) mod triples;
mod views;

pub(super) fn tok(c: char) -> String {
    format!("spk_{}", c.to_string().repeat(43))
}

pub(super) fn t_etl() -> String {
    tok('A')
}
pub(super) fn t_prom() -> String {
    tok('B')
}
pub(super) fn t_old() -> String {
    tok('C')
}

/// Fixture options.
#[derive(Clone)]
pub(super) struct Fixture {
    pub enabled: bool,
    pub read_only: bool,
    /// bob's `wiki = "write"` grant
    pub bob_wiki: bool,
    /// bob's `"team-*" = "read"` grant
    pub bob_team: bool,
    pub public_url: &'static str,
    /// more TOML (`[oidc]`, `[proxy]`, …)
    pub extra: String,
    /// the values of `--gsp-direct-naming`
    pub gsp_direct_naming: Vec<String>,
    /// `--rate-limit` values (`query@ds=1/min`); empty: no rate limiter
    pub rate_limits: Vec<&'static str>,
}

impl Default for Fixture {
    fn default() -> Self {
        Fixture {
            enabled: true,
            read_only: false,
            bob_wiki: true,
            bob_team: true,
            public_url: "http://localhost:3030",
            extra: String::new(),
            gsp_direct_naming: Vec::new(),
            rate_limits: Vec::new(),
        }
    }
}

pub(super) fn config_text(f: &Fixture) -> String {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let mut bob = Vec::new();
    if f.bob_wiki {
        bob.push(r#"wiki = "write""#);
    }
    if f.bob_team {
        bob.push(r#""team-*" = "read""#);
    }
    format!(
        r#"
version = 1

[server]
public_url = "{public_url}"

[anonymous]
datasets = {{ public = "read" }}

[roles.wiki-editors]
datasets = {{ wiki = "write" }}

[[users]]
name = "alice"
password = "{alice}"
server = ["server-admin"]

[[users]]
name = "bob"
password = "{bob_pw}"
datasets = {{ {bob} }}

[[users]]
name = "carol"
password = "{carol}"
datasets = {{ wiki = "admin", "wiki-*" = "admin" }}

[[tokens]]
name = "etl"
hash = "{etl}"
datasets = {{ wiki = "write" }}

[[tokens]]
name = "prometheus"
hash = "{prom}"
server = ["metrics"]

[[tokens]]
name = "old"
hash = "{old}"
datasets = {{ wiki = "read" }}
expires = "2020-01-01T00:00:00Z"

[external]
allowed_groups = ["sparkles"]
[external.group_roles]
"kg-editors" = ["wiki-editors"]

[cors]
origins = ["https://yasgui.example"]
{extra}
"#,
        public_url = f.public_url,
        alice = h("alice-pw"),
        bob_pw = h("bob-pw"),
        bob = bob.join(", "),
        carol = h("carol-pw"),
        etl = token_hash(&t_etl()),
        prom = token_hash(&t_prom()),
        old = token_hash(&t_old()),
        extra = f.extra,
    )
}

#[allow(dead_code)]
pub(super) struct AuthServer {
    pub dir: tempfile::TempDir,
    pub config: PathBuf,
    pub state: Arc<AppState>,
    pub app: Router,
    pub fixture: Fixture,
}

#[allow(dead_code)]
impl AuthServer {
    pub fn auth(&self) -> Arc<Auth> {
        self.state.auth.clone().unwrap()
    }

    pub fn write_config(&self, f: &Fixture) {
        std::fs::write(&self.config, config_text(f)).unwrap();
    }

    pub fn restart(self) -> AuthServer {
        let AuthServer {
            dir,
            config,
            state,
            fixture,
            app,
        } = self;
        sparkles_runtime::auth::flush(&state);
        drop(app);
        drop(state);
        let (state, app) = open_state(dir.path(), &config, &fixture);
        AuthServer {
            dir,
            config,
            state,
            app,
            fixture,
        }
    }
}

fn open_state(
    dir: &std::path::Path,
    config: &std::path::Path,
    f: &Fixture,
) -> (Arc<AppState>, Router) {
    let mut st = AppState::new(dir, StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.read_only = f.read_only;
    st.gsp_direct_naming =
        sparkles_runtime::state::GspDirectNaming::parse(&f.gsp_direct_naming).unwrap();
    st.outbound.allow_private = true;
    if f.enabled {
        st.auth = Some(Arc::new(Auth::open(config, dir).unwrap().0));
    }
    if !f.rate_limits.is_empty() {
        let sources = sparkles_runtime::ratelimit::Sources {
            flags: f.rate_limits.iter().map(|s| s.to_string()).collect(),
            auth: f.enabled,
            ..Default::default()
        };
        st.rate_limit = sources.load().unwrap().map(|cfg| {
            Arc::new(
                sparkles_runtime::ratelimit::RateLimiter::new(&cfg)
                    .unwrap()
                    .with_keyer(Arc::new(sparkles_runtime::auth::PrincipalKeyer)),
            )
        });
    }
    let st = Arc::new(st);
    for name in ["wiki", "team-a", "secret", "public"] {
        let ds = st.attach(name, DbType::Mem, None).unwrap();
        ds.store
            .load(&[Source::from_bytes(
                format!("<http://ex.org/{name}> <http://ex.org/p> \"1\" .").into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
    }
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    let app = router(st.clone());
    (st, app)
}

pub(super) fn build(f: Fixture) -> AuthServer {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("auth.toml");
    std::fs::write(&config, config_text(&f)).unwrap();
    let (state, app) = open_state(dir.path(), &config, &f);
    AuthServer {
        dir,
        config,
        state,
        app,
        fixture: f,
    }
}

pub(super) fn auth_server() -> AuthServer {
    build(Fixture::default())
}

pub(super) fn basic(user: &str, pw: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"))
    )
}

pub(super) fn b(user: &str) -> String {
    basic(user, &format!("{user}-pw"))
}

pub(super) fn bearer(t: &str) -> String {
    format!("Bearer {t}")
}

#[allow(dead_code)]
pub(super) struct R {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

#[allow(dead_code)]
impl R {
    pub fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn err(&self) -> J {
        let mut j = self.json();
        assert!(j["requestId"].is_string(), "no requestId in {j}");
        j.as_object_mut().unwrap().remove("requestId");
        j
    }
    pub fn all(&self, name: &str) -> Vec<String> {
        self.headers
            .get_all(name)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
    }
    pub fn header(&self, name: &str) -> String {
        self.all(name).into_iter().next().unwrap_or_default()
    }
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.set_cookie(name)
            .map(|c| c.split(';').next().unwrap().to_string())
    }
    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.all("set-cookie").into_iter().find(|c| {
            c.starts_with(&format!("{name}=")) || c.starts_with(&format!("__Host-{name}="))
        })
    }
}

pub(super) fn default_peer() -> Peer {
    Peer::Tcp("127.0.0.2:1".parse().unwrap())
}

pub(super) async fn call_from(
    app: &Router,
    peer: Peer,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> R {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .extension(ConnectInfo(peer));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    R {
        status,
        headers,
        body,
    }
}

pub(super) async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> R {
    call_from(app, default_peer(), method, uri, headers, body).await
}

pub(super) async fn get_as(app: &Router, uri: &str, auth: Option<&str>) -> R {
    match auth {
        Some(a) => call(app, "GET", uri, &[("authorization", a)], "").await,
        None => call(app, "GET", uri, &[], "").await,
    }
}

#[allow(dead_code)]
pub(super) async fn update_as(app: &Router, ds: &str, auth: &str, update: &str) -> R {
    call(
        app,
        "POST",
        &format!("/{ds}/update"),
        &[
            ("authorization", auth),
            ("content-type", "application/sparql-update"),
        ],
        update,
    )
    .await
}

pub(super) const ASK: &str = "/sparql?query=ASK%7B%7D";
#[allow(dead_code)]
pub(super) const INSERT: &str = "INSERT DATA { <a:a> <a:b> <a:c> }";

#[allow(dead_code)]
pub(super) fn head(st: &AppState, ds: &str) -> u64 {
    st.get(ds).unwrap().store.head_commit().seq
}

pub(super) fn names(v: &J) -> Vec<String> {
    let mut n: Vec<String> = v["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_string())
        .collect();
    n.sort();
    n
}

pub(super) async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(30), Duration::from_millis(20)).await
}

pub(super) async fn password_session(s: &AuthServer, user: &str) -> (String, String) {
    let r = call(
        &s.app,
        "POST",
        "/$/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", s.fixture.public_url),
        ],
        &format!(r#"{{"user":"{user}","password":"{user}-pw"}}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let cookie = r.cookie("sparkles_session").unwrap();
    let csrf = csrf_of(&s.app, &cookie).await;
    (cookie, csrf)
}

pub(super) async fn csrf_of(app: &Router, cookie: &str) -> String {
    let who = call(app, "GET", "/$/whoami", &[("cookie", cookie)], "")
        .await
        .json();
    who["csrfToken"].as_str().unwrap().to_string()
}

#[allow(dead_code)]
pub(super) async fn metric(app: &Router, line_prefix: &str) -> u64 {
    let m = get_as(app, "/$/metrics", Some(&bearer(&t_prom())))
        .await
        .text();
    m.lines()
        .find(|l| l.starts_with(line_prefix))
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no metric {line_prefix} in\n{m}"))
}

#[derive(Clone, Default)]
struct Buf(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
    type Writer = Buf;
    fn make_writer(&'a self) -> Buf {
        self.clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_cost_is_bounded() {
    let s = auth_server();
    let auth = s.state.auth.clone().unwrap();
    let verifications = || auth.metrics.password_verifications.load(Ordering::Relaxed);
    let before = verifications();
    let mut handles = Vec::new();
    for _ in 0..50 {
        let app = s.app.clone();
        handles.push(tokio::spawn(async move {
            get_as(&app, &format!("/wiki{ASK}"), Some(&b("bob")))
                .await
                .status
        }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(verifications() - before, 1);

    // a failure costs every request a verification of its own; one client has at most
    // its share of the verification queue, so the guesses go in waves of that size (more
    // at once would be refused as busy, which `one_network_cannot_fill_the_verification_queue`
    // covers)
    let before = verifications();
    let wave = auth.verifications_per_client();
    for _ in 0..50usize.div_ceil(wave) {
        let mut handles = Vec::new();
        for _ in 0..wave {
            let app = s.app.clone();
            handles.push(tokio::spawn(async move {
                get_as(&app, &format!("/wiki{ASK}"), Some(&basic("nobody", "x")))
                    .await
                    .status
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), StatusCode::UNAUTHORIZED);
        }
    }
    assert_eq!(
        verifications() - before,
        (50usize.div_ceil(wave) * wave) as u64
    );
}
