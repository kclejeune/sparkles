//! One independently drained Tokio runtime per open data directory.
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use sparkles_runtime::config::launch::Target;
use sparkles_runtime::{
    THREAD_STACK, auth, shutdown,
    state::{AppState, DbType},
};
use std::{
    collections::HashMap,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{oneshot, watch};

pub const EXPOSURE: &str = "/_desktop/v1/exposure";
pub const SAVE: &str = "/_desktop/v1/save";
pub const INSTANCES: &str = "/_desktop/v1/instances";
pub const CONNECT: &str = "/_desktop/v1/connect";
pub const VIEW: &str = "/_desktop/v1/view";
const WINDOW: &str = "x-sparkles-window";
const CAPABILITY: &str = "x-sparkles-capability";
const GENERATION: &str = "x-sparkles-generation";

pub const PREVIEW: &str = "/_desktop/v1/reset/preview";
pub const COMMIT: &str = "/_desktop/v1/reset/commit";
pub fn secret() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone)]
pub struct Grant {
    pub capability: String,
    pub generation: u64,
}

type Windows = Arc<Mutex<HashMap<String, Grant>>>;

#[derive(Clone)]
pub struct Window {
    pub label: String,
    pub generation: u64,
    windows: Windows,
}

impl Window {
    // Closing the window revokes even an already streaming save. Serialize
    // the final rename with revocation, never the dialog or body transfer.
    pub fn while_current<T>(&self, action: impl FnOnce() -> T) -> Option<T> {
        let windows = self.windows.lock().unwrap();
        let grant = windows.get(&self.label)?;
        (grant.generation == self.generation).then(action)
    }
}

#[derive(Clone)]
pub struct Session {
    pub origin: String,
    pub token: String,
    pub remote: bool,
    temporary: bool,
    windows: Windows,
    stopped: watch::Receiver<()>,
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

impl Session {
    fn new(listener: &TcpListener, stopped: watch::Receiver<()>) -> Result<Self> {
        Ok(Self {
            origin: format!("http://{}", listener.local_addr()?),
            token: secret()?,
            remote: false,
            temporary: false,
            windows: Windows::default(),
            stopped,
        })
    }

    pub fn grant(&self, label: &str, generation: u64) -> Result<Grant> {
        let grant = Grant {
            capability: secret()?,
            generation,
        };
        self.windows
            .lock()
            .unwrap()
            .insert(label.into(), grant.clone());
        Ok(grant)
    }

    pub fn revoke(&self, label: &str) {
        self.windows.lock().unwrap().remove(label);
    }

    fn window(&self, headers: &HeaderMap) -> Result<Window, StatusCode> {
        let capability = single(headers, CAPABILITY).ok_or(StatusCode::UNAUTHORIZED)?;
        let label = single(headers, WINDOW).ok_or(StatusCode::FORBIDDEN)?;
        let windows = self.windows.lock().unwrap();
        let grant = windows.get(label).ok_or(StatusCode::CONFLICT)?;
        if !bool::from(capability.as_bytes().ct_eq(grant.capability.as_bytes())) {
            return Err(StatusCode::FORBIDDEN);
        }
        if single(headers, GENERATION).and_then(|n| n.parse().ok()) != Some(grant.generation) {
            return Err(StatusCode::CONFLICT);
        }
        Ok(Window {
            label: label.into(),
            generation: grant.generation,
            windows: self.windows.clone(),
        })
    }

    // Even public assets must come from this listener. Reject foreign
    // origins before dispatch, including browser preflights.
    async fn check_origin(State(session): State<Self>, request: Request, next: Next) -> Response {
        let headers = request.headers();
        if single(headers, "host") != session.origin.strip_prefix("http://")
            || (headers.contains_key(header::ORIGIN)
                && single(headers, "origin") != Some(session.origin.as_str()))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        next.run(request).await
    }

    // WebSocket constructors only allow subprotocols. Never treat an
    // arbitrary HTTP request carrying a WebSocket key as an upgrade.
    async fn authorize(State(session): State<Self>, mut request: Request, next: Next) -> Response {
        let path = request.uri().path();
        let private = matches!(
            path,
            SAVE | VIEW | INSTANCES | CONNECT | EXPOSURE | PREVIEW | COMMIT
        );
        if !private
            && (matches!(path, "/_desktop/v1" | "/$/desktop")
                || path.starts_with("/_desktop/v1/")
                || path.starts_with("/$/desktop/"))
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        let ws = !private
            && request.method() == Method::GET
            && request.headers().contains_key(header::SEC_WEBSOCKET_KEY)
            && single(request.headers(), "upgrade")
                .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let headers = request.headers();
        let supplied = if ws {
            single(headers, "sec-websocket-protocol").and_then(|v| v.strip_prefix("sparkles,"))
        } else {
            single(headers, "authorization").and_then(|v| v.strip_prefix("Bearer "))
        };
        if !supplied
            .is_some_and(|v| bool::from(v.trim_start().as_bytes().ct_eq(session.token.as_bytes())))
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        // Browsers can omit Origin on same-origin reads. Writes and
        // upgrades must provide the exact origin checked above.
        if (ws || !matches!(*request.method(), Method::GET | Method::HEAD))
            && !headers.contains_key(header::ORIGIN)
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if matches!(path, PREVIEW | COMMIT) && (session.remote || session.temporary) {
            return StatusCode::FORBIDDEN.into_response();
        }
        if private {
            match session.window(headers) {
                Ok(window) => {
                    request.extensions_mut().insert(window);
                }
                Err(status) => return status.into_response(),
            }
        }
        let headers = request.headers_mut();
        headers.remove(header::AUTHORIZATION);
        headers.remove(header::SEC_WEBSOCKET_PROTOCOL);
        for name in [WINDOW, CAPABILITY, GENERATION] {
            headers.remove(name);
        }
        let mut response = next.run(request).await;
        if ws && response.status() == StatusCode::SWITCHING_PROTOCOLS {
            response
                .headers_mut()
                .insert(header::SEC_WEBSOCKET_PROTOCOL, "sparkles".parse().unwrap());
        }
        response
    }
}

const GRACE: Duration = Duration::from_secs(2);
// One shared budget across all workspaces, including the HTTP grace period,
// cancellation of blocking requests, worker drain and final flush.
pub const SHUTDOWN_WAIT: Duration = GRACE
    .saturating_add(shutdown::CANCEL_WAIT.saturating_mul(2))
    .saturating_add(Duration::from_secs(1));

pub struct Server {
    pub session: Session,
    _temporary: Option<tempfile::TempDir>,
    stop: Option<watch::Sender<()>>,
    done: mpsc::Receiver<Result<()>>,
    released: mpsc::Receiver<()>,
    sharing: Option<sparkles_runtime::config::session::Advertisement>,
    runtime: tokio::runtime::Handle,
    pub state: std::sync::Weak<AppState>,
}

impl Server {
    /// Only the immutable application shell is public. Mount it *outside*
    /// the protected fallback so no Sparkles route can match a static request.
    pub fn open(path: PathBuf, assets: Router, bridge: Router) -> Result<Self> {
        Self::start(Target::Catalog(path), assets, bridge)
    }

    pub fn start(target: Target, assets: Router, bridge: Router) -> Result<Self> {
        let mut temporary = None;
        let (state, backend) = match target {
            Target::Remote(base) => (None, crate::transport::router(base)?),
            local => {
                let (path, store) = match local {
                    Target::Store(p) => {
                        let temp = tempfile::tempdir()?;
                        let dir = temp.path().to_owned();
                        temporary = Some(temp);
                        (dir, Some(p))
                    }
                    Target::Catalog(p) => (p, None),
                    _ => unreachable!(),
                };
                let state = Arc::new(AppState::new(
                    &path,
                    Default::default(),
                    Duration::from_secs(30),
                )?);
                if let Some(store) = store {
                    state.attach_existing("main", &store)?;
                } else if state.datasets().is_empty() && state.unavailable_datasets().is_empty() {
                    state.create("main", DbType::Persistent)?;
                }
                let backend = sparkles_http::router(state.clone());
                (Some(state), backend)
            }
        };
        Self::serve(assets, bridge, state, backend, temporary)
    }

    pub fn shared(
        owner: sparkles_runtime::config::session::DesktopOwner,
        assets: Router,
        view: Router,
    ) -> Result<Self> {
        Self::serve(assets, view, None, crate::transport::shared(owner)?, None)
    }

    fn serve(
        assets: Router,
        bridge: Router,
        state: Option<Arc<AppState>>,
        backend: Router,
        temporary: Option<tempfile::TempDir>,
    ) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let (stop, mut stopped) = watch::channel(());
        let mut session = Session::new(&listener, stopped.clone())?;
        session.remote = state.is_none();
        session.temporary = temporary.is_some();
        let api = bridge
            .fallback_service(backend)
            .layer(middleware::from_fn_with_state(
                session.clone(),
                Session::authorize,
            ));
        let app = assets
            .fallback_service(api)
            .layer(middleware::from_fn_with_state(
                session.clone(),
                Session::check_origin,
            ));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .thread_stack_size(THREAD_STACK)
            .worker_threads(2)
            .enable_all()
            .build()?;
        let managed = if let Some(state) = &state {
            let _enter = runtime.enter();
            Some(sparkles_runtime::lifecycle::Managed::start(
                state.clone(),
                vec![],
                Default::default(),
                |_, _| Ok(()),
                |e| eprintln!("Sparkles startup failed: {e:#}"),
            )?)
        } else {
            None
        };
        let released = state
            .as_ref()
            .map_or_else(|| mpsc::channel().1, |s| s.catalog.release_notification());
        let handle = runtime.handle().clone();
        let weak = state.as_ref().map(Arc::downgrade).unwrap_or_default();
        let (finished, done) = mpsc::channel();
        thread::Builder::new()
            .name("sparkles-workspace".into())
            .stack_size(THREAD_STACK)
            .spawn(move || {
                let (drain, draining) = oneshot::channel();
                let control = managed.as_ref().map(|m| m.control());
                let result = runtime.block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(listener)?;
                    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
                        let _ = stopped.changed().await;
                        if let Some(c) = control {
                            c.drain();
                        }
                        let _ = drain.send(());
                    });
                    shutdown::drain(std::future::IntoFuture::into_future(serve), draining, GRACE)
                        .await
                });
                // Do not detach Tokio blocking jobs that may still hold the catalog.
                // The desktop retains the completion handle through catalog release.
                drop(runtime);
                let workers = managed.map_or(Ok(()), |m| {
                    m.shutdown(std::time::Instant::now() + shutdown::CANCEL_WAIT)
                });
                if let Some(s) = &state {
                    auth::flush(s);
                }
                drop(state);
                let _ = finished.send(
                    result
                        .context("Sparkles listener failed")
                        .and(workers.context("Sparkles worker shutdown failed")),
                );
            })?;
        Ok(Self {
            session,
            stop: Some(stop),
            _temporary: temporary,
            done,
            released,
            runtime: handle,
            sharing: None,
            state: weak,
        })
    }

    pub fn exposure(
        &mut self,
        enabled: bool,
        name: &str,
        layout: sparkles_runtime::config::layout::Layout,
    ) -> Result<()> {
        if !enabled {
            self.sharing.take();
            return Ok(());
        }
        ensure!(
            self._temporary.is_none() && self.stop.is_some(),
            "Sharing requires an open catalog"
        );
        let state = self
            .state
            .upgrade()
            .context("Remote views cannot share a catalog")?;
        self.sharing.take_if(|sharing| sharing.expired());
        ensure!(
            self.sharing.is_none(),
            "CLI sharing is already on. Revoke it before sharing again."
        );
        let _guard = self.runtime.enter();
        // This listener receives only the data router. No assets, window
        // grants, WebView token or native handlers cross this boundary.
        self.sharing = Some(sparkles_runtime::config::session::Advertisement::desktop(
            &state.data_dir,
            name,
            layout,
            sparkles_http::router(state.clone()),
        )?);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.sharing.take();
        // Dropping the only sender stops the listener and any pending imports.
        self.session.windows.lock().unwrap().clear();
        self.stop.take();
    }

    /// None means that the caller must retain this server and wait again.
    pub fn completion(&self, timeout: Duration) -> Option<Result<()>> {
        // Managed::shutdown may return a timeout while a maintenance task still
        // owns the catalog. Even a failed or panicked server must retain its slot
        // until the catalog itself has released the lock. Both waits share a budget.
        let start = std::time::Instant::now();
        if matches!(
            self.released.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return None;
        }
        match self
            .done
            .recv_timeout(timeout.saturating_sub(start.elapsed()))
        {
            Ok(result) => Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(anyhow::anyhow!(
                "Workspace thread terminated unexpectedly"
            ))),
        }
    }

    /// Final quit waits off the event loop, including for a worker that
    /// outlived Managed::shutdown. Catalog release disconnects this channel.
    pub fn join(self) -> Result<()> {
        let _ = self.released.recv();
        self.done
            .recv()
            .context("Workspace thread terminated unexpectedly")?
    }

    #[cfg(test)]
    fn wait(&self) -> Result<()> {
        self.completion(SHUTDOWN_WAIT)
            .context("Workspace shutdown timed out")?
    }
}

pub const EXTENSIONS: &[&str] = &["ttl", "trig", "nt", "nq", "rdf", "jsonld", "owl"];

fn content_type(path: &Path) -> Result<&'static str> {
    Ok(
        match path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "ttl" => "text/turtle",
            "trig" => "application/trig",
            "nt" => "application/n-triples",
            "nq" => "application/n-quads",
            "rdf" | "owl" => "application/rdf+xml",
            "jsonld" => "application/ld+json",
            _ => anyhow::bail!("Unsupported RDF file: {}", path.display()),
        },
    )
}

impl Session {
    /// Stream a native selection through the normal Graph Store write path.
    /// POST without a graph selector preserves named graphs in dataset syntaxes.
    pub async fn import(&self, dataset: &str, path: &Path) -> Result<()> {
        ensure!(
            sparkles_runtime::state::valid_name(dataset),
            "Invalid dataset"
        );
        // The native confirmation dialog can outlive its workspace. Never
        // send file contents to a port after its listener has been released.
        let mut stopped = self.stopped.clone();
        tokio::select! {
            biased;
            _ = stopped.changed() => anyhow::bail!("Workspace closed"),
            result = self.append(dataset, path) => result,
        }
    }

    async fn append(&self, dataset: &str, path: &Path) -> Result<()> {
        let mime = content_type(path)?;
        ensure!(path.is_file(), "Expected a regular file");
        let file = tokio::fs::File::open(path).await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let response = client
            .post(format!("{}/{dataset}/data", self.origin))
            .bearer_auth(&self.token)
            .header(header::ORIGIN, &self.origin)
            .header(header::CONTENT_TYPE, mime)
            .body(reqwest::Body::wrap_stream(
                tokio_util::io::ReaderStream::new(file),
            ))
            .send()
            .await?;
        if !response.status().is_success() {
            anyhow::bail!("{}: {}", response.status(), response.text().await?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denies_recovery(session: &Session) -> Result<()> {
        let grant = session.grant("restricted", 42)?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;
        for path in [PREVIEW, COMMIT] {
            let response = client
                .post(format!("{}{path}", session.origin))
                .bearer_auth(&session.token)
                .header(header::ORIGIN, &session.origin)
                .header(WINDOW, "restricted")
                .header(CAPABILITY, &grant.capability)
                .header(GENERATION, 42)
                .send()?;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        Ok(())
    }

    #[test]
    fn loopback_remote_denies_recovery() -> Result<()> {
        let mut remote = Server::start(
            Target::Remote("http://127.0.0.1:48672".into()),
            Router::new(),
            Router::new(),
        )?;
        denies_recovery(&remote.session)?;
        remote.stop();
        remote.join()
    }

    fn start(path: &Path) -> Result<Server> {
        Server::open(path.to_owned(), Router::new(), Router::new())
    }

    #[test]
    fn temporary_catalog_preserves_one_existing_store_and_its_lock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut catalog = start(dir.path())?;
        catalog.stop();
        catalog.wait()?;
        let store = dir.path().join("databases/main");
        let open = |p| Server::start(Target::Store(p), Router::new(), Router::new());
        assert!(open(dir.path().join("missing")).is_err());
        let mut one = open(store.clone())?;
        denies_recovery(&one.session)?;
        assert!(open(store.clone()).is_err());
        let temporary = one._temporary.as_ref().unwrap().path().to_owned();
        assert!(temporary.join("catalog.lock").exists());
        assert!(!store.join("catalog.lock").exists());
        one.stop();
        one.join()?;
        assert!(!temporary.exists());
        assert!(store.join("CURRENT").is_file());
        let mut again = open(store)?;
        again.stop();
        again.join()
    }

    #[test]
    fn private_bridge_is_bound_to_a_live_window_on_this_listener() -> Result<()> {
        use axum::routing::get;
        let dir = tempfile::tempdir()?;
        let assets = Router::new().route("/ui/", get(|| async { "shell" }));
        let save = crate::download::routes(|window, name, _| async move {
            assert_eq!(window.label, "one");
            assert_eq!(name, "entity.ttl");
            StatusCode::NO_CONTENT
        });
        let bridge = crate::with_view(save, |view, update| {
            assert_eq!(view.label, "one");
            assert_eq!(update.dataset.as_deref(), Some("main"));
            StatusCode::NO_CONTENT
        })
        .route(
            PREVIEW,
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            COMMIT,
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/echo",
            get(|headers: HeaderMap| async move {
                for name in [
                    "authorization",
                    "sec-websocket-protocol",
                    WINDOW,
                    CAPABILITY,
                    GENERATION,
                ] {
                    assert!(!headers.contains_key(name));
                }
                StatusCode::NO_CONTENT
            }),
        );
        let mut server = Server::open(dir.path().into(), assets, bridge)?;
        let session = &server.session;
        let first = session.grant("one", 1)?;
        let second = session.grant("two", 2)?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;
        let url = |path: &str| format!("{}{path}", session.origin);
        let post = |path: &str| {
            client
                .post(url(path))
                .header(header::ORIGIN, &session.origin)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Sparkles-Filename", "entity.ttl")
                .body(r#"{"label":"one","dataset":"main","theme":"dark"}"#)
        };
        let authorized = |path: &str| post(path).bearer_auth(&session.token);
        let private = |path: &str| {
            authorized(path)
                .header(WINDOW, "one")
                .header(GENERATION, 1)
                .header(CAPABILITY, &first.capability)
        };

        assert_eq!(client.get(url("/ui/")).send()?.text()?, "shell");
        for path in ["/ui/", "/api/v1/datasets", SAVE, PREVIEW, COMMIT] {
            assert_eq!(
                client
                    .get(url(path))
                    .header(header::HOST, "foreign.test")
                    .send()?
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                client
                    .get(url(path))
                    .header(header::ORIGIN, "https://foreign.test")
                    .send()?
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            client
                .request(Method::OPTIONS, url(VIEW))
                .header(header::ORIGIN, "https://foreign.test")
                .send()?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            client
                .post(url("/main/data"))
                .bearer_auth(&session.token)
                .send()?
                .status(),
            StatusCode::FORBIDDEN
        );
        // The private bridge shares its first path segment with a valid dataset.
        server
            .state
            .upgrade()
            .unwrap()
            .create("_desktop", DbType::Persistent)?;
        let query = client
            .get(url("/_desktop/sparql?query=ASK%20%7B%7D"))
            .bearer_auth(&session.token)
            .header(header::ACCEPT, "application/sparql-results+json")
            .send()?
            .error_for_status()?
            .text()?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&query)?["boolean"],
            true
        );
        for path in ["/$/desktop/save", "/$/desktop/view", "/_desktop/v1/unknown"] {
            assert_eq!(post(path).send()?.status(), StatusCode::NOT_FOUND);
            assert_eq!(private(path).send()?.status(), StatusCode::NOT_FOUND);
        }
        assert_eq!(
            private("/_desktop/v2/save").send()?.status(),
            StatusCode::NOT_FOUND
        );
        for path in [SAVE, VIEW, PREVIEW, COMMIT] {
            assert_eq!(
                client.post(url(path)).send()?.status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(post(path).send()?.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(authorized(path).send()?.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                authorized(path)
                    .header(WINDOW, "one")
                    .header(GENERATION, 1)
                    .header(CAPABILITY, &second.capability)
                    .send()?
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                authorized(path)
                    .header(WINDOW, "one")
                    .header(GENERATION, 0)
                    .header(CAPABILITY, &first.capability)
                    .send()?
                    .status(),
                StatusCode::CONFLICT
            );
            assert_eq!(private(path).send()?.status(), StatusCode::NO_CONTENT);
        }
        assert_eq!(
            private(VIEW)
                .body(r#"{"label":"two","theme":"dark"}"#)
                .send()?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            client
                .get(url("/echo"))
                .bearer_auth(&session.token)
                .header(header::SEC_WEBSOCKET_PROTOCOL, "hidden")
                .header(WINDOW, "one")
                .header(CAPABILITY, &first.capability)
                .header(GENERATION, 1)
                .send()?
                .status(),
            StatusCode::NO_CONTENT
        );
        let pending = session.window(private(SAVE).build()?.headers()).unwrap();
        session.revoke("one");
        assert!(
            pending
                .while_current(|| panic!("stale save committed"))
                .is_none()
        );
        assert_eq!(private(SAVE).send()?.status(), StatusCode::CONFLICT);
        server.stop();
        server.wait()
    }

    #[test]
    fn api_is_private_and_the_workbench_needs_no_login() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut server = start(dir.path())?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;
        let session = &server.session;
        assert!(session.origin.starts_with("http://127.0.0.1:"));
        assert_eq!(session.token.len(), 64);
        for path in [
            "/api/v1/auth/me",
            "/api/v1/datasets",
            "/main/data",
            "/api/v1/datasets/main/live/ws",
        ] {
            let url = format!("{}{path}", session.origin);
            assert_eq!(client.get(&url).send()?.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                client.get(&url).bearer_auth("wrong").send()?.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let who = client
            .get(format!("{}/api/v1/auth/me", session.origin))
            .bearer_auth(&session.token)
            .send()?
            .error_for_status()?
            .text()?;
        let who: serde_json::Value = serde_json::from_str(&who)?;
        assert_eq!(who["authEnabled"], false);
        assert_eq!(who["principal"]["kind"], "local");
        let old = session.clone();
        server.stop();
        server.wait()?;
        assert!(client.get(&old.origin).send().is_err());
        let mut reopened = start(dir.path())?;
        assert_ne!(old.token, reopened.session.token);
        assert_eq!(
            client
                .get(format!("{}/api/v1/datasets", reopened.session.origin))
                .bearer_auth(old.token)
                .send()?
                .status(),
            StatusCode::UNAUTHORIZED
        );
        reopened.stop();
        reopened.wait()
    }

    #[test]
    fn import_survives_shutdown_with_named_graphs_intact() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("example.TrIG");
        std::fs::write(&file, "<urn:graph> { <urn:s> <urn:p> <urn:o> . }")?;
        let mut server = start(dir.path())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(server.session.import("main", &file))?;
        assert!(
            runtime
                .block_on(server.session.import("../main", &file))
                .is_err()
        );
        server.stop();
        server.wait()?;
        assert!(
            runtime
                .block_on(server.session.import("main", &file))
                .unwrap_err()
                .to_string()
                .contains("Workspace closed")
        );
        let mut reopened = start(dir.path())?;
        let result = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()?
            .get(format!("{}/main/data", reopened.session.origin))
            .header(header::ACCEPT, "application/n-quads")
            .bearer_auth(&reopened.session.token)
            .send()?
            .error_for_status()?
            .text()?;
        assert!(
            result.contains("<urn:s> <urn:p> <urn:o> <urn:graph>"),
            "{result}"
        );
        reopened.stop();
        reopened.wait()
    }

    #[test]
    fn entity_download_is_authenticated_and_contains_imported_rdf() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("example.ttl");
        std::fs::write(
            &file,
            "<http://example.com/Professor> a <http://www.w3.org/2002/07/owl#Class> .",
        )?;
        let mut server = start(dir.path())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(server.session.import("main", &file))?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;
        let url = format!(
            "{}/api/v1/datasets/main/ontology/term?iri=http%3A%2F%2Fexample.com%2FProfessor&format=ttl",
            server.session.origin
        );
        assert_eq!(client.get(&url).send()?.status(), StatusCode::UNAUTHORIZED);
        let response = client
            .get(url)
            .bearer_auth(&server.session.token)
            .send()?
            .error_for_status()?;
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()?
                .starts_with("text/turtle")
        );
        let rdf = response.text()?;
        assert!(rdf.contains("Professor") && rdf.contains("Class"), "{rdf}");
        server.stop();
        server.wait()
    }

    #[test]
    fn live_handshake_echoes_only_the_protocol_name() -> Result<()> {
        use std::io::{BufRead, BufReader, Write};
        let dir = tempfile::tempdir()?;
        let mut server = start(dir.path())?;
        let host = server.session.origin.strip_prefix("http://").unwrap();
        let mut socket = std::net::TcpStream::connect(host)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(
            socket,
            "GET /api/v1/datasets/main/live/ws HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\n\
            Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: sparkles, {}\r\n\r\n",
            server.session.token
        )?;
        let mut response = String::new();
        for line in BufReader::new(socket).lines() {
            let line = line?;
            if line.is_empty() {
                break;
            }
            response.push_str(&line);
            response.push('\n');
        }
        assert!(response.starts_with("HTTP/1.1 101"), "{response}");
        assert!(
            response
                .to_lowercase()
                .contains("sec-websocket-protocol: sparkles\n")
        );
        assert!(!response.contains(&server.session.token));
        server.stop();
        server.wait()
    }

    #[test]
    fn picker_formats_are_recognized() -> Result<()> {
        for ext in EXTENSIONS {
            content_type(Path::new(&format!("example.{ext}")))?;
        }
        assert!(content_type(Path::new("not-rdf.txt")).is_err());
        Ok(())
    }
}
