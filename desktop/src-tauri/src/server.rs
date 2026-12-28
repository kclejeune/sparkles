//! One independently drained Tokio runtime per open data directory.
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use sparkles_runtime::{
    THREAD_STACK, auth, shutdown,
    state::{AppState, DbType},
};
use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{oneshot, watch};

#[derive(Clone)]
pub struct Session {
    pub origin: String,
    pub token: String,
    stopped: watch::Receiver<()>,
}

impl Session {
    fn new(listener: &TcpListener, stopped: watch::Receiver<()>) -> Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self {
            origin: format!("http://{}", listener.local_addr()?),
            token,
            stopped,
        })
    }

    // The workbench uses fetch and XHR. WebSocket constructors only allow
    // subprotocols, so negotiate a constant name and strip the secret offer.
    async fn authorize(State(session): State<Self>, mut request: Request, next: Next) -> Response {
        let headers = request.headers_mut();
        if headers.get(header::HOST).and_then(|h| h.to_str().ok())
            != session.origin.strip_prefix("http://")
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        let ws = headers.contains_key(header::SEC_WEBSOCKET_KEY);
        let supplied = if ws {
            headers.remove(header::SEC_WEBSOCKET_PROTOCOL)
        } else {
            headers.remove(header::AUTHORIZATION)
        };
        let prefix = if ws { "sparkles," } else { "Bearer " };
        let valid = supplied
            .as_ref()
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.strip_prefix(prefix))
            .is_some_and(|v| bool::from(v.trim_start().as_bytes().ct_eq(session.token.as_bytes())));
        if !valid {
            return StatusCode::UNAUTHORIZED.into_response();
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
    stop: Option<watch::Sender<()>>,
    done: mpsc::Receiver<Result<()>>,
    released: mpsc::Receiver<()>,
    #[cfg(test)]
    pub state: std::sync::Weak<AppState>,
}

impl Server {
    /// Only the immutable application shell is public. Mount it *outside*
    /// the protected fallback so no Sparkles route can match a static request.
    pub fn open(path: PathBuf, assets: Router, bridge: Router) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let (stop, mut stopped) = watch::channel(());
        let session = Session::new(&listener, stopped.clone())?;
        let state = Arc::new(AppState::new(
            &path,
            Default::default(),
            Duration::from_secs(30),
        )?);
        if state.datasets().is_empty() && state.unavailable_datasets().is_empty() {
            state.create("main", DbType::Persistent)?;
        }
        let api = bridge
            .fallback_service(sparkles_http::router(state.clone()))
            .layer(middleware::from_fn_with_state(
                session.clone(),
                Session::authorize,
            ));
        let app = assets.fallback_service(api);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .thread_stack_size(THREAD_STACK)
            .worker_threads(2)
            .enable_all()
            .build()?;
        let managed = {
            let _enter = runtime.enter();
            sparkles_runtime::lifecycle::Managed::start(
                state.clone(),
                vec![],
                Default::default(),
                |_, _| Ok(()),
                |e| eprintln!("Sparkles startup failed: {e:#}"),
            )?
        };
        let released = state.catalog.release_notification();
        #[cfg(test)]
        let weak = Arc::downgrade(&state);
        let (finished, done) = mpsc::channel();
        thread::Builder::new()
            .name("sparkles-workspace".into())
            .stack_size(THREAD_STACK)
            .spawn(move || {
                let (drain, draining) = oneshot::channel();
                let control = managed.control();
                let result = runtime.block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(listener)?;
                    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
                        let _ = stopped.changed().await;
                        control.drain();
                        let _ = drain.send(());
                    });
                    shutdown::drain(std::future::IntoFuture::into_future(serve), draining, GRACE)
                        .await
                });
                // Do not detach Tokio blocking jobs that may still hold the catalog.
                // The desktop retains the completion handle through catalog release.
                drop(runtime);
                let workers = managed.shutdown(std::time::Instant::now() + shutdown::CANCEL_WAIT);
                auth::flush(&state);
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
            done,
            released,
            #[cfg(test)]
            state: weak,
        })
    }

    pub fn stop(&mut self) {
        // Dropping the only sender stops the listener and any pending imports.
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

    fn start(path: &Path) -> Result<Server> {
        Server::open(path.to_owned(), Router::new(), Router::new())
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
