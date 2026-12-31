//! A short-lived, private rendezvous file authenticates both ends of each
//! loopback stream. The client sends only a random request id until the
//! peer proves it read the matching challenge. The server requires the
//! second half before issuing a capability or accepting HTTP. No bearer is
//! stored on disk. Reconnecting always starts a new exchange.
use super::{
    identity,
    owner::{Connection, Owner, now},
};
use anyhow::{Result, ensure};
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use sparkles_client::credentials::private;
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

pub(super) const PROBE: u8 = 1;
pub(super) const ISSUE: u8 = 2;
const DATA: u8 = 3;
// Windows also checks the ACLs of both private endpoints through the
// system provider during the exchange.
const WAIT: Duration = Duration::from_secs(if cfg!(windows) { 30 } else { 8 });

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    owner: Owner,
    purpose: u8,
    expires: u64,
    server: [u8; 32],
    client: [u8; 32],
}

fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes)
}

fn request_path(id: Uuid) -> Result<PathBuf> {
    Ok(identity::directory()?.join(format!("request-{id}")))
}

struct Pending(PathBuf);
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn handshake(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    owner: Owner,
    purpose: u8,
) -> Result<()> {
    let id = Uuid::new_v4();
    let (challenge, _pending) = tokio::task::spawn_blocking(move || -> Result<_> {
        let pending = Pending(request_path(id)?);
        let challenge = Challenge {
            owner,
            purpose,
            expires: now()? + WAIT.as_secs(),
            server: random()?,
            client: random()?,
        };
        private::replace(&pending.0, &serde_json::to_vec(&challenge)?)?;
        Ok((challenge, pending))
    })
    .await??;
    stream.write_all(id.as_bytes()).await?;
    let mut proof = [0; 32];
    stream.read_exact(&mut proof).await?;
    ensure!(
        bool::from(proof.ct_eq(&challenge.server)),
        "local owner proof failed"
    );
    stream.write_all(&challenge.client).await?;
    ensure!(stream.read_u8().await? == purpose, "local session refused");
    Ok(())
}

pub(super) fn exchange(owner: &Owner, purpose: u8) -> Result<String> {
    let owner = owner.clone();
    // Callers include synchronous UI callbacks and commands that already
    // have a Tokio runtime. Never nest block_on on a runtime thread.
    std::thread::spawn(move || -> Result<String> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                tokio::time::timeout(WAIT, async {
                    let mut socket = tokio::net::TcpStream::connect(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        owner.ipc,
                    )))
                    .await?;
                    handshake(&mut socket, owner, purpose).await?;
                    let mut token = [0; 32];
                    if purpose == ISSUE {
                        socket.read_exact(&mut token).await?;
                    }
                    Ok(hex(&token))
                })
                .await?
            })
    })
    .join()
    .map_err(|_| anyhow::anyhow!("IPC worker stopped"))?
}

fn hex(token: &[u8; 32]) -> String {
    token.iter().map(|b| format!("{b:02x}")).collect()
}

// Apply the proof before hyper receives the socket, including when a pooled
// connection closed. A new listener on a reused port only sees the random id.
macro_rules! pinned {
    ($builder:expr,$owner:expr) => {{
        let owner = $owner.clone();
        $builder
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(WAIT)
            .connector_layer(tower::ServiceBuilder::new().and_then(move |socket| {
                let owner = owner.clone();
                async move {
                    let mut io = TokioIo::new(socket);
                    handshake(&mut io, owner, DATA)
                        .await
                        .map_err(tower::BoxError::from)?;
                    Ok(io.into_inner())
                }
            }))
    }};
}

impl Connection {
    pub fn blocking(&self) -> Result<reqwest::blocking::Client> {
        Ok(pinned!(reqwest::blocking::Client::builder(), self.owner)
            .timeout(None)
            .build()?)
    }
    pub fn http(&self) -> reqwest::ClientBuilder {
        pinned!(reqwest::Client::builder(), self.owner)
    }
}

#[derive(Clone)]
struct Access {
    owner: Owner,
    active: Arc<std::sync::atomic::AtomicBool>,
    tokens: Arc<Mutex<HashMap<String, Instant>>>,
}

fn allowed(method: &str, path: &str) -> bool {
    if method == "GET"
        && matches!(
            path,
            "/api/v1/openapi.json" | "/api/v1/datasets" | "/api/v1/server/live"
        )
    {
        return true;
    }
    if method == "POST"
        && let Some(ds) = path.strip_prefix('/').and_then(|p| p.strip_suffix("/data"))
    {
        let Ok(name) = percent_encoding::percent_decode_str(ds).decode_utf8() else {
            return false;
        };
        return match name.split_once('@') {
            Some((ds, branch)) => {
                crate::state::valid_name(ds) && crate::state::valid_branch_name(branch)
            }
            None => crate::state::valid_name(&name),
        };
    }
    let Some((ds, operation)) = path
        .strip_prefix("/api/v1/datasets/")
        .and_then(|p| p.split_once('/'))
    else {
        return false;
    };
    let Ok(name) = percent_encoding::percent_decode_str(ds).decode_utf8() else {
        return false;
    };
    crate::state::valid_name(&name)
        && matches!(
            (method, operation),
            (
                "POST",
                "sparql" | "sparql/plan" | "update" | "patch" | "upload"
            ) | (
                "GET",
                "branches"
                    | "live"
                    | "stats"
                    | "schema"
                    | "schema/profiles"
                    | "schema/shapes"
                    | "schema/constraints"
                    | "schema/diff"
            )
        )
}

async fn authorize(
    State(access): State<Access>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let headers = request.headers();
    if request.uri().authority().is_some()
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::UPGRADE)
        || headers.get(header::HOST).and_then(|v| v.to_str().ok())
            != access.owner.session.origin.strip_prefix("http://")
        || !allowed(request.method().as_str(), request.uri().path())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !access.active.load(std::sync::atomic::Ordering::Acquire)
        || values.next().is_some()
        || !now().is_ok_and(|t| t < access.owner.session.expires_at)
        || !access
            .tokens
            .lock()
            .unwrap()
            .get(token)
            .is_some_and(|until| *until > Instant::now())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    request.headers_mut().remove(header::COOKIE);
    Ok(next.run(request).await)
}

async fn accept(socket: &mut tokio::net::TcpStream, access: Access, path: PathBuf) -> Result<bool> {
    let mut id = [0; 16];
    socket.read_exact(&mut id).await?;
    let owner = access.owner.clone();
    let challenge = tokio::task::spawn_blocking(move || -> Result<_> {
        let file = request_path(Uuid::from_bytes(id))?;
        let data = private::read(&file)?.ok_or_else(|| anyhow::anyhow!("unknown request"))?;
        fs::remove_file(file)?;
        let request: Challenge = serde_json::from_slice(&data)?;
        ensure!(
            request.owner == owner && request.expires >= now()?,
            "session changed"
        );
        owner.verify(&path)?;
        Ok(request)
    })
    .await??;
    socket.write_all(&challenge.server).await?;
    let mut proof = [0; 32];
    socket.read_exact(&mut proof).await?;
    ensure!(
        bool::from(proof.ct_eq(&challenge.client)),
        "local client proof failed"
    );
    ensure!(
        access.active.load(std::sync::atomic::Ordering::Acquire)
            && now()? < access.owner.session.expires_at,
        "sharing withdrawn"
    );
    ensure!(
        challenge.purpose == PROBE || access.owner.desktop.is_some(),
        "server requires login"
    );
    socket.write_u8(challenge.purpose).await?;
    if challenge.purpose == ISSUE {
        let token = random()?;
        {
            let mut tokens = access.tokens.lock().unwrap();
            tokens.retain(|_, expires| *expires > Instant::now());
            ensure!(tokens.len() < 4096, "too many CLI sessions");
            tokens.insert(hex(&token), Instant::now() + Duration::from_secs(120));
        }
        socket.write_all(&token).await?;
    }
    Ok(challenge.purpose == DATA)
}

pub(super) async fn listen(
    listener: tokio::net::TcpListener,
    owner: Owner,
    path: PathBuf,
    backend: Option<Router>,
    active: Arc<std::sync::atomic::AtomicBool>,
) {
    let access = Access {
        owner,
        active,
        tokens: Default::default(),
    };
    let app = backend.map(|backend| {
        Router::new()
            .fallback_service(backend)
            .layer(middleware::from_fn_with_state(access.clone(), authorize))
    });
    // Dropping the set cancels both pending handshakes and established
    // streams. No detached task retains the catalog after revocation.
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let incoming = tokio::select! {
            Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            result = listener.accept(), if tasks.len() < 128 => result,
        };
        let Ok((mut stream, _)) = incoming else { break };
        let (access, path, app) = (access.clone(), path.clone(), app.clone());
        tasks.spawn(async move {
            if let Ok(Ok(true)) =
                tokio::time::timeout(WAIT, accept(&mut stream, access, path)).await
                && let Some(app) = app
            {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        hyper_util::service::TowerToHyperService::new(app),
                    )
                    .await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_data_routes_reach_the_embedded_router() {
        assert!(allowed("GET", "/api/v1/server/live"));
        assert!(!allowed("POST", "/api/v1/server/live"));
        assert!(allowed("POST", "/api/v1/datasets/main/update"));
        assert!(allowed("POST", "/api/v1/datasets/my%2Ddataset/sparql"));
        let branches = "/api/v1/datasets/main/branches";
        assert!(allowed("GET", branches));
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            assert!(!allowed(method, branches), "{method} {branches}");
        }
        for path in [
            "/_desktop/v1/save",
            "/_desktop/v1/view",
            "/_desktop/v1/reset/commit",
            "/_desktop/v1/wipe",
            "/api/v1/server/settings",
            "/api/v1/auth/tokens",
            "/api/v1/datasets/main%2Fsettings/sparql",
            "/api/v1/datasets/../update",
            "/api/v1/datasets/main/settings",
            "/api/v1/datasets/main/branches/review",
            "/$/datasets",
            "/$/data",
        ] {
            for method in ["GET", "PUT", "POST", "PATCH", "DELETE"] {
                assert!(!allowed(method, path), "{method} {path}")
            }
        }
    }
}
