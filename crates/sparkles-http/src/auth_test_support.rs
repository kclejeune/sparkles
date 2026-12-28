//! Shared router auth fixture, request/response, credential, audit, and mock-model helpers
//! used by `router_tests::auth` across `sparkles-http`, `sparkles-mcp`, `sparkles-assist`,
//! and `sparkles-server`.

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode};
use base64::Engine;
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::auth::{Auth, Peer, hash_password_with, token_hash};
use sparkles_runtime::state::{AppState, DbType};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

pub use sparkles_runtime::auth::hash_password_with as raw_hash_password_with;

/// Query suffix for a minimal SPARQL `ASK` request.
pub const ASK: &str = "/sparql?query=ASK%7B%7D";
/// Minimal SPARQL `INSERT DATA` update for write-authorization checks.
pub const INSERT: &str = "INSERT DATA { <a:a> <a:b> <a:c> }";

/// Fast argon2id password hash for in-process test fixtures.
pub fn pw_hash(pw: &str) -> String {
    hash_password_with(pw, 8, 1, 1).unwrap()
}

/// Fast argon2id hash for the conventional test password `"{name}-pw"`.
pub fn user_pw(name: &str) -> String {
    pw_hash(&format!("{name}-pw"))
}

/// Deterministic bearer token string `spk_<c repeated 43 times>`.
pub fn tok(c: char) -> String {
    format!("spk_{}", c.to_string().repeat(43))
}

pub fn t_etl() -> String {
    tok('A')
}

pub fn t_prom() -> String {
    tok('B')
}

pub fn t_old() -> String {
    tok('C')
}

/// HTTP `Basic` authorization header value for `user:pw`.
pub fn basic(user: &str, pw: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"))
    )
}

/// HTTP `Basic` authorization header value for conventional user `user` (`"{user}-pw"`).
pub fn b(user: &str) -> String {
    basic(user, &format!("{user}-pw"))
}

/// HTTP `Bearer` authorization header value for token `t`.
pub fn bearer(t: &str) -> String {
    format!("Bearer {t}")
}

/// Form-urlencoded percent encoding for query-string values.
pub fn enc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Load in-memory RDF text into `store`.
pub fn load_rdf(store: &sparkles::store::Store, data: &str, format: oxrdfio::RdfFormat) {
    store
        .load(&[Source::from_bytes(data.as_bytes().to_vec(), format, None)])
        .unwrap();
}

/// Fixture options shared across router auth suites.
#[derive(Clone)]
pub struct Fixture {
    pub enabled: bool,
    pub read_only: bool,
    pub lock_config: bool,
    /// bob's `wiki = "write"` grant
    pub bob_wiki: bool,
    /// bob's `"team-*" = "read"` grant
    pub bob_team: bool,
    pub public_url: &'static str,
    /// more TOML (`[oidc]`, `[proxy]`, ...)
    pub extra: String,
    /// the values of `--gsp-direct-naming`
    pub gsp_direct_naming: Vec<String>,
    /// `serve --mcp` with these more MCP flags; `None`: no MCP endpoint
    pub mcp: Option<Vec<&'static str>>,
    /// `--rate-limit` values (`query@ds=1/min`); empty: no rate limiter
    pub rate_limits: Vec<&'static str>,
}

impl Default for Fixture {
    fn default() -> Self {
        Fixture {
            enabled: true,
            read_only: false,
            lock_config: false,
            bob_wiki: true,
            bob_team: true,
            public_url: "http://localhost:3030",
            extra: String::new(),
            gsp_direct_naming: Vec::new(),
            mcp: None,
            rate_limits: Vec::new(),
        }
    }
}

/// The shared fixture policy: anonymous reads `public`; alice is server-admin; bob writes
/// `wiki` and reads `team-*`; carol administers `wiki` and `wiki-*`; static tokens `etl`
/// (writes wiki), `prometheus` (metrics) and `old` (expired); OIDC and proxy identities in
/// group `sparkles` are admitted, and `kg-editors` write `wiki`.
pub fn config_text(f: &Fixture) -> String {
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
        alice = user_pw("alice"),
        bob_pw = user_pw("bob"),
        bob = bob.join(", "),
        carol = user_pw("carol"),
        etl = token_hash(&t_etl()),
        prom = token_hash(&t_prom()),
        old = token_hash(&t_old()),
        extra = f.extra,
    )
}

/// Function that opens an [`AppState`] and builds the crate-specific [`Router`] for a fixture.
pub type OpenStateFn = fn(&Path, &Path, &Fixture) -> (Arc<AppState>, Router);

/// Apply the standard fixture settings (read-only mode, GSP direct naming, private outbound
/// access for loopback test servers, auth policy, and rate limits) to `st`.
pub fn configure_auth_state(st: &mut AppState, dir: &Path, config: &Path, f: &Fixture) {
    st.read_only = f.read_only;
    st.config_registry.lock_config = f.lock_config;
    st.gsp_direct_naming =
        sparkles_runtime::state::GspDirectNaming::parse(&f.gsp_direct_naming).unwrap();
    // SERVICE and LOAD tests call a listener on 127.0.0.1.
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
}

/// Attach the standard `wiki`, `team-a`, `secret`, and `public` in-memory datasets and mark
/// the server phase as `Ready`.
pub fn attach_default_datasets(st: &Arc<AppState>) {
    for name in ["wiki", "team-a", "secret", "public"] {
        let ds = st.attach(name, DbType::Mem, None).unwrap();
        load_rdf(
            &ds.store,
            &format!("<http://ex.org/{name}> <http://ex.org/p> \"1\" ."),
            oxrdfio::RdfFormat::NTriples,
        );
    }
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
}

/// Open an authenticated [`AppState`] and [`Router`] from `dir`, `config`, and `f`, invoking
/// `make_state` to create the initial state, `after_auth` after auth/rate-limits are installed,
/// and `make_router` to assemble the crate's router.
pub fn open_state_with(
    dir: &Path,
    config: &Path,
    f: &Fixture,
    make_state: impl FnOnce(&Path) -> AppState,
    after_auth: impl FnOnce(&mut AppState, &Fixture),
    make_router: impl FnOnce(Arc<AppState>) -> Router,
) -> (Arc<AppState>, Router) {
    let mut st = make_state(dir);
    configure_auth_state(&mut st, dir, config, f);
    after_auth(&mut st, f);
    let st = Arc::new(st);
    attach_default_datasets(&st);
    let app = make_router(st.clone());
    (st, app)
}

/// Open a default [`AppState`] with a 30-second query timeout.
pub fn default_app_state(dir: &Path, opts: StoreOptions) -> AppState {
    AppState::new(dir, opts, Duration::from_secs(30)).unwrap()
}

/// In-process authenticated router test server.
pub struct AuthServer {
    pub dir: tempfile::TempDir,
    pub config: PathBuf,
    pub state: Arc<AppState>,
    pub app: Router,
    pub fixture: Fixture,
    reopen: OpenStateFn,
}

impl AuthServer {
    /// Assemble an [`AuthServer`] from pre-built components and a `reopen` function.
    pub fn from_parts(
        dir: tempfile::TempDir,
        config: PathBuf,
        state: Arc<AppState>,
        app: Router,
        fixture: Fixture,
        reopen: OpenStateFn,
    ) -> Self {
        Self {
            dir,
            config,
            state,
            app,
            fixture,
            reopen,
        }
    }

    /// Build a new [`AuthServer`] with `f` using `reopen` to open state and build the router.
    pub fn build(f: Fixture, reopen: OpenStateFn) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("auth.toml");
        std::fs::write(&config, config_text(&f)).unwrap();
        let (state, app) = reopen(dir.path(), &config, &f);
        Self {
            dir,
            config,
            state,
            app,
            fixture: f,
            reopen,
        }
    }

    pub fn auth(&self) -> Arc<Auth> {
        self.state.auth.clone().unwrap()
    }

    /// Rewrite the configuration file.
    pub fn write_config(&self, f: &Fixture) {
        std::fs::write(&self.config, config_text(f)).unwrap();
    }

    /// Open a new server state from the same data directory and configuration (a restart).
    pub fn restart(self) -> Self {
        let AuthServer {
            dir,
            config,
            state,
            fixture,
            app,
            reopen,
        } = self;
        sparkles_runtime::auth::flush(&state);
        drop(app);
        drop(state);
        let (state, app) = reopen(dir.path(), &config, &fixture);
        AuthServer {
            dir,
            config,
            state,
            app,
            fixture,
            reopen,
        }
    }
}

/// Build an [`AuthServer`] with the default fixture plus `extra` TOML configuration.
pub fn build_extra_with(extra: impl Into<String>, reopen: OpenStateFn) -> AuthServer {
    AuthServer::build(
        Fixture {
            extra: extra.into(),
            ..Default::default()
        },
        reopen,
    )
}

/// Build an [`AuthServer`] with `extra` TOML, attach `ds_name` of type `kind`, and load RDF `data`.
pub fn build_with_dataset_and(
    extra: impl Into<String>,
    ds_name: &str,
    kind: DbType,
    data: &str,
    format: oxrdfio::RdfFormat,
    reopen: OpenStateFn,
) -> AuthServer {
    let s = build_extra_with(extra, reopen);
    let ds = s.state.attach(ds_name, kind, None).unwrap();
    load_rdf(&ds.store, data, format);
    s
}

/// Build an authenticated server with custom [`StoreOptions`] and only `ds_name` attached
/// (without the default `wiki`/`team-a`/`secret`/`public` datasets).
pub fn build_custom_auth_with(
    extra: impl Into<String>,
    opts: StoreOptions,
    ds_name: &str,
    data: &str,
    format: oxrdfio::RdfFormat,
    make_state: impl FnOnce(&Path, StoreOptions) -> AppState,
    make_router: impl FnOnce(Arc<AppState>) -> Router,
) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture {
        extra: extra.into(),
        ..Default::default()
    };
    let config = dir.path().join("auth.toml");
    std::fs::write(&config, config_text(&f)).unwrap();
    let mut st = make_state(dir.path(), opts);
    st.auth = Some(Arc::new(Auth::open(&config, dir.path()).unwrap().0));
    let st = Arc::new(st);
    let ds = st.attach(ds_name, DbType::Mem, None).unwrap();
    load_rdf(&ds.store, data, format);
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    let app = make_router(st.clone());
    (dir, st, app)
}

/// Captured HTTP response from an in-process router call.
pub struct R {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl R {
    pub fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The JSON error body without its `requestId` (which differs per request).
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

    /// The `name=value` of the `Set-Cookie` for cookie `name` or `__Host-name`
    /// (without attributes).
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.set_cookie(name)
            .map(|c| c.split(';').next().unwrap().to_string())
    }

    /// The whole `Set-Cookie` value for cookie `name` or `__Host-name`.
    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.all("set-cookie").into_iter().find(|c| {
            c.starts_with(&format!("{name}=")) || c.starts_with(&format!("__Host-{name}="))
        })
    }
}

/// The peer of test requests unless stated: not a trusted proxy.
pub fn default_peer() -> Peer {
    Peer::Tcp("127.0.0.2:1".parse().unwrap())
}

/// Send an in-process request to `app` appearing to originate from `peer`.
pub async fn call_from(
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

/// Send an in-process request to `app` from [`default_peer`].
pub async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> R {
    call_from(app, default_peer(), method, uri, headers, body).await
}

/// Send a `GET` request with an optional `Authorization` header.
pub async fn get_as(app: &Router, uri: &str, auth: Option<&str>) -> R {
    match auth {
        Some(a) => call(app, "GET", uri, &[("authorization", a)], "").await,
        None => call(app, "GET", uri, &[], "").await,
    }
}

/// Send a `POST /{ds}/update` SPARQL Update request authenticated with `auth`.
pub async fn update_as(app: &Router, ds: &str, auth: &str, update: &str) -> R {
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

/// Send an `application/json` request with an optional raw `Authorization` header value.
pub async fn call_json_auth(
    app: &Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: &str,
) -> R {
    match auth {
        Some(a) => {
            call(
                app,
                method,
                uri,
                &[("authorization", a), ("content-type", "application/json")],
                body,
            )
            .await
        }
        None => {
            call(
                app,
                method,
                uri,
                &[("content-type", "application/json")],
                body,
            )
            .await
        }
    }
}

/// Send an `application/json` request authenticated as Basic user `user` (`"{user}-pw"`).
pub async fn call_json_user(app: &Router, method: &str, uri: &str, user: &str, body: &str) -> R {
    call_json_auth(app, method, uri, Some(&b(user)), body).await
}

pub async fn post_json_user(app: &Router, user: &str, uri: &str, body: &str) -> R {
    call_json_user(app, "POST", uri, user, body).await
}

pub async fn put_json_user(app: &Router, user: &str, uri: &str, body: &str) -> R {
    call_json_user(app, "PUT", uri, user, body).await
}

pub async fn patch_json_user(app: &Router, user: &str, uri: &str, body: &str) -> R {
    call_json_user(app, "PATCH", uri, user, body).await
}

pub async fn delete_as(app: &Router, uri: &str, auth: &str) -> R {
    call(app, "DELETE", uri, &[("authorization", auth)], "").await
}

/// Execute `GET /{ds}/sparql?query=...` as `user` with `Accept: text/csv`, returning sorted
/// data rows (excluding the CSV header).
pub async fn sparql_csv_rows(
    app: &Router,
    ds: &str,
    user: &str,
    query: &str,
) -> Result<Vec<String>, (StatusCode, String)> {
    let r = call(
        app,
        "GET",
        &format!("/{ds}/sparql?query={}", enc(query)),
        &[("authorization", &b(user)), ("accept", "text/csv")],
        "",
    )
    .await;
    if r.status != StatusCode::OK {
        return Err((r.status, r.text()));
    }
    let mut v: Vec<String> = r.text().lines().skip(1).map(str::to_string).collect();
    v.sort();
    Ok(v)
}

/// Execute `POST {uri}` with `Content-Type: application/sparql-query` and
/// `Accept: application/sparql-results+json` as Basic user `user`.
pub async fn sparql_post_json(app: &Router, uri: &str, user: &str, query: &str) -> R {
    call(
        app,
        "POST",
        uri,
        &[
            ("authorization", &b(user)),
            ("content-type", "application/sparql-query"),
            ("accept", "application/sparql-results+json"),
        ],
        query,
    )
    .await
}

/// Head commit sequence number for dataset `ds`.
pub fn head(st: &AppState, ds: &str) -> u64 {
    st.get(ds).unwrap().store.head_commit().seq
}

/// Sorted dataset names from a `/$/datasets` JSON response.
pub fn names(v: &J) -> Vec<String> {
    let mut n: Vec<String> = v["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_string())
        .collect();
    n.sort();
    n
}

/// The whoami `csrfToken` of a session cookie.
pub async fn csrf_of(app: &Router, cookie: &str) -> String {
    let who = call(app, "GET", "/api/v1/auth/me", &[("cookie", cookie)], "")
        .await
        .json();
    who["csrfToken"].as_str().unwrap().to_string()
}

/// A UI session: `Cookie` value and CSRF token, from a password login as `user`.
pub async fn password_session(s: &AuthServer, user: &str) -> (String, String) {
    let r = call(
        &s.app,
        "POST",
        "/api/v1/auth/login",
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

/// The value of an `sparkles_auth_*` or other metric line.
pub async fn metric(app: &Router, line_prefix: &str) -> u64 {
    let m = get_as(app, "/$/metrics", Some(&bearer(&t_prom())))
        .await
        .text();
    m.lines()
        .find(|l| l.starts_with(line_prefix))
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no metric {line_prefix} in\n{m}"))
}

/// In-memory buffer implementing [`tracing_subscriber::fmt::MakeWriter`] for audit log capture.
#[derive(Clone, Default)]
pub struct Buf(pub Arc<parking_lot::Mutex<Vec<u8>>>);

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

/// Parse all `sparkles::audit` JSON log lines recorded in `buf`.
pub fn audit_records(buf: &Buf) -> Vec<J> {
    String::from_utf8(buf.0.lock().clone())
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<J>(line).ok())
        .filter(|record| record["target"] == "sparkles::audit")
        .collect()
}

/// Run `run` under a JSON tracing subscriber and return its result with captured
/// `sparkles::audit` records.
pub fn capture_audit<T>(run: impl FnOnce() -> T) -> (T, Vec<J>) {
    // While a single dispatcher exists, tracing computes the interest of a callsite first
    // hit on another thread from that thread's default (none, in parallel tests) and
    // caches it for everyone; a second live dispatcher turns that shortcut off.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(buf.clone())
        .finish();
    let result = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        run()
    });
    (result, audit_records(&buf))
}

/// Build a [`sparkles_runtime::models::Models`] wired to a local mock OpenAI endpoint with
/// private outbound access enabled for the requested `roles`.
pub fn mock_models(
    url: &str,
    provider: &str,
    roles: &[&str],
    structured_output: bool,
) -> Arc<sparkles_runtime::models::Models> {
    let mut prov = json!({
        "kind": "openai",
        "endpoint": url,
        "requestTimeoutSecs": 5,
        "allowedModels": ["m"]
    });
    if structured_output {
        prov["structuredOutput"] = json!("json-schema");
    }
    let pair = json!({ "provider": provider, "model": "m" });
    let mut role_map = serde_json::Map::new();
    for role in roles {
        role_map.insert((*role).to_string(), json!([pair]));
    }
    let cfg = json!({
        "providers": { provider: prov },
        "roles": role_map,
    });
    Arc::new(sparkles_runtime::models::Models::new(
        sparkles_runtime::models::ModelsConfig::parse(&cfg.to_string()).unwrap(),
        Default::default(),
        sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
    ))
}

/// Write `settings_json` to a temporary `settings.json`, load its declared settings, and
/// install them on `state` for test drift scenarios.
pub fn replace_declared_settings(state: &AppState, settings_json: &J) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(&f, settings_json.to_string()).unwrap();
    let declared = sparkles_runtime::settings::Settings::load(&f, None)
        .unwrap()
        .declared();
    state.settings.replace_declared_for_test(declared);
    dir
}

/// Shared graph-level grant dataset and user policy matrix (C12).
pub mod graphs_fixture {
    use super::user_pw;

    /// The dataset `graphs`: the default graph, `http://ex/a/1`, `http://ex/a/2` and
    /// `http://ex/b/1`, each with a `fox`-labelled subject.
    pub const DATA: &str = r#"@prefix ex: <http://ex/> .
ex:d ex:p "default fox" .
<http://ex/a/1> { ex:a1 ex:p "alpha fox" . ex:a1 ex:q ex:d . }
<http://ex/a/2> { ex:a2 ex:p "alpha two" . }
<http://ex/b/1> { ex:b1 ex:p "secret fox" . ex:b1 ex:q ex:a1 . ex:a1 ex:q ex:b1 . }
"#;

    /// Users of the graph-grant matrix, each with the password `<name>-pw`:
    /// * `gfull` writes the whole dataset;
    /// * `gra` reads `http://ex/a/*`;
    /// * `grad` reads the default graph and `http://ex/a/*`, and writes `http://ex/a/1`;
    /// * `gep` reads every graph, through the Graph Store reads only;
    /// * `gupd` writes every graph, through `update` only;
    /// * `gmix` reads every graph through `query` and only `http://ex/a/1` through `gsp-r`.
    pub fn users() -> String {
        format!(
            r#"
[[users]]
name = "gfull"
password = "{gfull}"
datasets = {{ graphs = "write" }}

[[users]]
name = "gra"
password = "{gra}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["http://ex/a/*"]

[[users]]
name = "grad"
password = "{grad}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "http://ex/a/*"]
[[users.grants]]
dataset = "graphs"
level = "write"
graphs = ["http://ex/a/1"]

[[users]]
name = "gep"
password = "{gep}"
[[users.grants]]
dataset = "graphs"
level = "read"
endpoints = ["gsp-r"]

[[users]]
name = "gupd"
password = "{gupd}"
[[users.grants]]
dataset = "graphs"
level = "write"
endpoints = ["update"]

[[users]]
name = "gmix"
password = "{gmix}"
[[users.grants]]
dataset = "graphs"
level = "read"
endpoints = ["query"]
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["http://ex/a/1"]
endpoints = ["gsp-r", "info"]
"#,
            gfull = user_pw("gfull"),
            gra = user_pw("gra"),
            grad = user_pw("grad"),
            gep = user_pw("gep"),
            gupd = user_pw("gupd"),
            gmix = user_pw("gmix"),
        )
    }
}

/// Shared triple-protection dataset and user policy matrix (C12 Phase 2).
pub mod triples_fixture {
    use super::{tok, user_pw};
    use sparkles_runtime::auth::token_hash;

    /// The dataset `hr`, all in the default graph.
    pub const DATA: &str = r#"@prefix ex: <http://ex/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:alice ex:salary 100 ; ex:name "Alice" ; rdfs:label "alice fox" .
ex:bob a ex:InPatient ; ex:name "Bob" ; rdfs:label "bob fox" .
ex:InPatient rdfs:subClassOf ex:Patient .
ex:d1 a ex:Doc ; ex:owner "tcarol" ; ex:title "carol's" ; rdfs:label "carol fox" .
ex:d2 a ex:Doc ; ex:owner "dave" ; ex:title "dave's" ; rdfs:label "dave fox" .
"#;

    /// The protections and users, each with the password `<name>-pw`:
    /// * `tadmin` has `admin`, which lifts every protection;
    /// * `tstaff` writes the dataset, under every protection;
    /// * `thr` also reads and writes salaries (role `hr`);
    /// * `tdoc` also reads patients (role `doctor`);
    /// * `tcarol` reads the dataset and her own documents.
    pub fn users() -> String {
        format!(
            r#"
[[protections]]
name = "salaries"
dataset = "hr"
predicates = ["http://ex/salary"]

[[protections]]
name = "patients"
dataset = "hr"
classes = ["http://ex/Patient"]

[[protections]]
name = "docs"
dataset = "hr"
classes = ["http://ex/Doc"]
pattern = "?s ex:owner ?user"
prefixes = {{ ex = "http://ex/" }}

[roles.hr]
datasets = {{ hr = "write" }}
[[roles.hr.grants]]
dataset = "hr"
level = "write"
lifts = ["salaries"]

[roles.doctor]
[[roles.doctor.grants]]
dataset = "hr"
level = "read"
lifts = ["patients"]

[[users]]
name = "tadmin"
password = "{tadmin}"
datasets = {{ hr = "admin" }}

[[users]]
name = "tstaff"
password = "{tstaff}"
datasets = {{ hr = "write" }}

[[users]]
name = "thr"
password = "{thr}"
roles = ["hr"]

[[users]]
name = "tdoc"
password = "{tdoc}"
roles = ["doctor"]
datasets = {{ hr = "read" }}

[[users]]
name = "tcarol"
password = "{tcarol}"
datasets = {{ hr = "read" }}

[[tokens]]
name = "tcarol"
hash = "{token}"
datasets = {{ hr = "read" }}
"#,
            token = token_hash(&tok('W')),
            tadmin = user_pw("tadmin"),
            tstaff = user_pw("tstaff"),
            thr = user_pw("thr"),
            tdoc = user_pw("tdoc"),
            tcarol = user_pw("tcarol"),
        )
    }
}
