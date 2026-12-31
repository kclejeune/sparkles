//! Fixed-base relay. Build both messages from scratch. In particular a remote
//! Location, Set-Cookie, script, or WebSocket subprotocol never reaches the shell.
use axum::{
    Router,
    body::Body,
    extract::{
        FromRequestParts, Request, State,
        ws::{Message, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use sparkles_client::credentials::{LoginGeneration, saved_with_generation};
use sparkles_runtime::{
    http::catalog,
    obs::{X_REQUEST_ID, valid_request_id},
};
use std::sync::{Arc, Mutex, Weak};
use tokio_tungstenite::{
    Connector,
    tungstenite::{Message as Frame, client::IntoClientRequest},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Relay {
    base: String,
    http: reqwest::Client,
    // Remote windows never share listeners. Reconnecting creates a fresh
    // shell, which loads identity, permissions and revisions from scratch.
    generation: Arc<LoginGeneration>,
    stale: CancellationToken,
    active: Arc<Mutex<Weak<CancellationToken>>>,
}

impl Relay {
    // Requests, response bodies and upgraded sockets hold the strong handles.
    // Share one poller per window and stop it after the last transfer ends.
    fn watch_login(&self) -> Arc<CancellationToken> {
        let mut active = self.active.lock().unwrap();
        if let Some(handle) = active.upgrade() {
            return handle;
        }
        let handle = Arc::new(self.stale.clone());
        *active = Arc::downgrade(&handle);
        let transfers = active.clone();
        let generation = self.generation.clone();
        let base = self.base.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let Some(stale) = transfers.upgrade() else {
                    break;
                };
                if stale.is_cancelled() {
                    break;
                }
                let generation = generation.clone();
                let base = base.clone();
                let current =
                    tokio::task::spawn_blocking(move || generation.is_current(&base)).await;
                if !matches!(current, Ok(Ok(true))) {
                    stale.cancel();
                    break;
                }
            }
        });
        handle
    }
}

pub fn router(base: String) -> anyhow::Result<Router> {
    anyhow::ensure!(
        sparkles_runtime::config::instances::base_url(&base, false)? == base,
        "invalid deployment URL"
    );
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(sparkles_tls::ClientOptions::default().load()?.config())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()?;
    let (_, generation) = saved_with_generation(&base)?;
    Ok(Router::new().fallback(relay).with_state(Relay {
        base,
        http,
        generation: Arc::new(generation),
        stale: CancellationToken::new(),
        active: Default::default(),
    }))
}

// A shared catalog never enters the saved-login relay, including on renewal.
// The WebView has only its own shell token. Every upstream connection uses
// the Desktop proof, even if a different process reuses the port.
#[derive(Clone)]
struct Shared {
    owner: sparkles_runtime::config::session::DesktopOwner,
    base: String,
    http: reqwest::Client,
    capability: Arc<tokio::sync::Mutex<(std::time::Instant, String)>>,
}

pub fn shared(owner: sparkles_runtime::config::session::DesktopOwner) -> anyhow::Result<Router> {
    let issued = std::time::Instant::now();
    let connection = owner.connect()?;
    Ok(Router::new().fallback(shared_request).with_state(Shared {
        owner,
        http: connection.http().build()?,
        base: connection.base,
        capability: Arc::new(tokio::sync::Mutex::new((issued, connection.token))),
    }))
}

impl Shared {
    async fn token(&self) -> anyhow::Result<String> {
        let mut current = self.capability.lock().await;
        // Renew before the two-minute lifetime. Never retry a dispatched write.
        if current.0.elapsed() >= std::time::Duration::from_secs(90) {
            let owner = self.owner.clone();
            let issued = std::time::Instant::now();
            let next = tokio::task::spawn_blocking(move || owner.connect()).await??;
            *current = (issued, next.token);
        }
        Ok(current.1.clone())
    }

    async fn forward(&self, req: Request) -> anyhow::Result<Response> {
        let uri = req.uri();
        if uri.authority().is_some()
            || uri.scheme().is_some()
            || req.headers().contains_key(header::UPGRADE)
            || !allowed(req.method(), uri.path())
        {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
        let token = self.token().await?;
        // The shell needs its effective grants at startup. Never forward
        // identity requests to the embedded server's local administrator.
        if req.method() == Method::GET {
            match uri.path() {
                "/api/v1/auth/config" => {
                    return Ok(axum::Json(serde_json::json!({"enabled":true})).into_response());
                }
                "/api/v1/auth/me" => {
                    let list = self
                        .http
                        .get(format!("{}/api/v1/datasets", self.base))
                        .bearer_auth(token)
                        .send()
                        .await?
                        .error_for_status()?
                        .bytes()
                        .await?;
                    let list: serde_json::Value = serde_json::from_slice(&list)?;
                    let mut grants = serde_json::Map::new();
                    for dataset in list["datasets"]
                        .as_array()
                        .ok_or_else(|| anyhow::anyhow!("missing datasets"))?
                    {
                        if let Some(name) = dataset["name"].as_str() {
                            grants.insert(name.into(), "write".into());
                        }
                    }
                    return Ok(axum::Json(serde_json::json!({
                        "authEnabled":true, "principal":{"kind":"token","name":"Shared workspace"},
                        "method":"bearer", "server":[], "datasets":grants,
                        "canMintTokens":false, "logout":false
                    }))
                    .into_response());
                }
                _ => (),
            }
        }
        // Translate the workbench's Fuseki paths to the owner's data API.
        // allowed() already validated both the dataset and optional branch.
        let mut url = format!("{}{}", self.base, uri.path_and_query().unwrap());
        if req.method() == Method::POST
            && let Some((target, operation @ ("sparql" | "update" | "patch" | "upload"))) =
                uri.path()[1..].split_once('/')
        {
            let (dataset, branch) = target
                .split_once('@')
                .map_or((target, None), |(ds, b)| (ds, Some(b)));
            url = format!("{}/api/v1/datasets/{dataset}/{operation}", self.base);
            if let Some(query) = uri.query() {
                url.push('?');
                url.push_str(query);
            }
            if let Some(branch) = branch {
                url.push(if uri.query().is_some() { '&' } else { '?' });
                url.push_str("branch=");
                url.push_str(branch);
            }
        }
        send(
            &self.http,
            req,
            url,
            Some(token),
            false,
            Arc::new(CancellationToken::new()),
        )
        .await
    }
}

async fn shared_request(State(shared): State<Shared>, req: Request) -> Response {
    shared
        .forward(req)
        .await
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

fn allowed(method: &Method, path: &str) -> bool {
    if !path.starts_with('/')
        || path.contains(['%', '\\', ';'])
        || path[1..].split('/').any(|s| matches!(s, "" | "." | ".."))
        || path.starts_with("/_")
        || path.starts_with("/ui/")
        || path.starts_with("/$/desktop")
        || path.starts_with("/api/v1/auth/")
            && !matches!(path, "/api/v1/auth/me" | "/api/v1/auth/config")
        || path == "/api/v1/server/instances"
    {
        return false;
    }
    catalog::ROUTES.iter().any(|(template, methods)| {
        if !methods.contains(&method.as_str()) || template.contains("{*") {
            return false;
        }
        if !(template.starts_with("/api/v1/")
            || template.starts_with("/$/")
            || template.starts_with("/{ds}"))
        {
            return false;
        }
        let mut parts = path.split('/');
        template.split('/').all(|pattern| {
            let Some(value) = parts.next() else {
                return false;
            };
            match pattern {
                "{ds}" => match value.split_once('@') {
                    Some((dataset, branch)) => {
                        template.starts_with("/{ds}")
                            && sparkles_runtime::state::valid_name(dataset)
                            && sparkles_runtime::state::valid_branch_name(branch)
                    }
                    None => sparkles_runtime::state::valid_name(value),
                },
                _ if pattern.starts_with('{') => !value.is_empty(),
                _ => value == pattern,
            }
        }) && parts.next().is_none()
    })
}

fn login_changed() -> Response {
    (
        StatusCode::CONFLICT,
        [("cache-control", "no-store"), ("x-sparkles-desktop-error", "login-changed")],
        axum::Json(serde_json::json!({
            "code": "login-changed",
            "error": "The saved login changed. Open a new window and review the target before writing."
        })),
    ).into_response()
}

async fn relay(State(relay): State<Relay>, req: Request) -> Response {
    let uri = req.uri();
    if uri.authority().is_some() || uri.scheme().is_some() || !allowed(req.method(), uri.path()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let url = format!("{}{}", relay.base, uri.path_and_query().unwrap());
    let ws = req.headers().contains_key(header::UPGRADE);
    if ws && !uri.path().ends_with("/live/ws") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if relay.stale.is_cancelled() {
        return login_changed();
    }
    let base = relay.base.clone();
    let Ok(Ok((login, generation))) =
        tokio::task::spawn_blocking(move || saved_with_generation(&base)).await
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if generation != *relay.generation {
        relay.stale.cancel();
        return login_changed();
    }
    tokio::select! {
        biased;
        _ = relay.stale.cancelled() => login_changed(),
        result = send(&relay.http, req, url, login.map(|c| c.token), ws, relay.watch_login()) =>
            result.unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response()),
    }
}

fn request_id(headers: &HeaderMap) -> Option<&HeaderValue> {
    let mut values = headers.get_all(&X_REQUEST_ID).iter();
    let id = values.next()?;
    (values.next().is_none() && valid_request_id(id.as_bytes())).then_some(id)
}

async fn send(
    http: &reqwest::Client,
    req: Request,
    url: String,
    token: Option<String>,
    ws: bool,
    stale: Arc<CancellationToken>,
) -> anyhow::Result<Response> {
    if ws {
        let (mut parts, _) = req.into_parts();
        let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
            return Ok(StatusCode::BAD_REQUEST.into_response());
        };
        let mut offer = url.replacen("http", "ws", 1).into_client_request()?;
        if let Some(id) = request_id(&parts.headers) {
            offer.headers_mut().insert(X_REQUEST_ID.clone(), id.clone());
        }
        if let Some(t) = token {
            offer
                .headers_mut()
                .insert(header::AUTHORIZATION, format!("Bearer {t}").parse()?);
        }
        let mut tls = sparkles_tls::ClientOptions::default().load()?.config();
        tls.alpn_protocols.clear();
        let connect = tokio_tungstenite::connect_async_tls_with_config(
            offer,
            None,
            false,
            Some(Connector::Rustls(std::sync::Arc::new(tls))),
        );
        let result = tokio::time::timeout(std::time::Duration::from_secs(15), connect).await?;
        let (mut upstream, handshake) = match result {
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status().is_client_error() => {
                return Ok(r.status().into_response());
            }
            other => other?,
        };
        let mut response = upgrade.on_upgrade(move |mut shell| async move {
            let pump = async {
                loop {
                    tokio::select! {
                        data = shell.recv() => match data {
                            Some(Ok(Message::Text(s))) => {
                                if upstream.send(Frame::Text(s.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                            _ => break,
                        },
                        data = upstream.next() => match data {
                            Some(Ok(Frame::Text(s))) => {
                                if shell.send(Message::Text(s.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Frame::Ping(_) | Frame::Pong(_))) => continue,
                            _ => break,
                        }
                    }
                }
            };
            // Cancellation must also interrupt a blocked send in either direction.
            stale.run_until_cancelled(pump).await;
        });
        if let Some(id) = request_id(handshake.headers()) {
            response
                .headers_mut()
                .insert(X_REQUEST_ID.clone(), id.clone());
        }
        return Ok(response);
    }
    let mut builder = http.request(req.method().clone(), url);
    if let Some(id) = request_id(req.headers()) {
        builder = builder.header(&X_REQUEST_ID, id);
    }
    for name in [
        "accept",
        "content-type",
        "if-match",
        "if-none-match",
        "range",
        "prefer",
        "idempotency-key",
        "x-sparkles-branch",
        "if-ingest-confirmation",
        "last-event-id",
        "sparkles-commit-message",
        "sparkles-write-source",
        "sparkles-dry-run",
        "sparkles-progress",
        "sparkles-query-digest",
        "sparkles-query-owner",
        "sparkles-license-policy",
        "sparkles-min-commit",
        "sparkles-min-commit-wait",
    ] {
        for value in req.headers().get_all(name) {
            builder = builder.header(name, value);
        }
    }
    if let Some(t) = token {
        builder = builder.bearer_auth(t);
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        builder = builder.body(reqwest::Body::wrap_stream(
            req.into_body().into_data_stream(),
        ));
    }
    let remote = builder.send().await?;
    let status = remote.status();
    anyhow::ensure!(
        !status.is_redirection() || status == StatusCode::NOT_MODIFIED,
        "remote redirect refused"
    );
    let mut response = Response::builder()
        .status(status)
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox; frame-ancestors 'none'",
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(mime) = remote.headers().get(header::CONTENT_TYPE) {
        let kind = mime
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .trim()
            .to_ascii_lowercase();
        if kind.contains("html")
            || kind.contains("script")
            || kind == "image/svg+xml"
            || kind == "text/css"
        {
            return Ok(if status.is_client_error() || status.is_server_error() {
                status
            } else {
                StatusCode::BAD_GATEWAY
            }
            .into_response());
        }
        response = response.header(header::CONTENT_TYPE, mime);
    }
    if let Some(id) = request_id(remote.headers()) {
        response = response.header(&X_REQUEST_ID, id);
    }
    for name in [
        "etag",
        "content-range",
        "content-disposition",
        "retry-after",
        "x-sparkles-revision",
        "accept-post",
        "memento-datetime",
        "ratelimit",
        "ratelimit-policy",
        "sparkles-dataset-id",
        "sparkles-branch",
        "sparkles-branch-id",
        "sparkles-commit",
        "sparkles-dry-run",
        "sparkles-dry-run-outcome",
        "sparkles-validation",
        "sparkles-at",
        "sparkles-head",
        "sparkles-changes-next",
        "sparkles-diff-from",
        "sparkles-diff-to",
        "sparkles-diff-added",
        "sparkles-diff-removed",
        "sparkles-query-id",
        "sparkles-query-version",
        "sparkles-query-digest",
        "sparkles-graph-scope",
        "sparkles-describe-truncated",
        "sparkles-inferences",
        "sparkles-reasoning",
        "sparkles-read-receipt",
        "sparkles-format-changed",
        "sparkles-ontology-etag",
        "sparkles-ontology-generation",
        "sparkles-schema-report",
        "sparkles-license-warning",
        "sparkles-replication",
        "sparkles-replication-next",
        "sparkles-settings-tag",
    ] {
        for v in remote.headers().get_all(name) {
            response = response.header(name, v);
        }
    }
    Ok(response.body(response_body(remote, stale))?)
}

fn response_body(mut remote: reqwest::Response, stale: Arc<CancellationToken>) -> Body {
    // Hyper can stop polling the body while flushing a stalled socket. Keep
    // the upstream read independently cancellable, with one chunk of lookahead.
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let cancel = stale.clone();
    tokio::spawn(async move {
        let pump = async {
            while let Ok(permit) = tx.reserve().await {
                let chunk = remote.chunk().await;
                let done = !matches!(chunk, Ok(Some(_)));
                permit.send(chunk);
                if done {
                    break;
                }
            }
        };
        // Interrupt both the wait for channel capacity and an idle read.
        tokio::select! {
            biased;
            _ = cancel.cancelled() => (),
            _ = tx.closed() => (),
            _ = pump => (),
        }
    });

    // Reject queued bytes after logout. Only an explicit upstream EOF can
    // finish a download successfully.
    Body::from_stream(futures_util::stream::try_unfold(
        (rx, stale),
        |(mut rx, stale)| async move {
            let result = rx.recv().await;
            anyhow::ensure!(!stale.is_cancelled(), "saved login changed");
            let chunk = result.ok_or_else(|| anyhow::anyhow!("response interrupted"))??;
            Ok(chunk.map(|bytes| (bytes, (rx, stale))))
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Server;
    use sparkles_runtime::config::launch::Target;
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    #[test]
    fn strict_routes() {
        for path in [
            "/_desktop/v1/save",
            "/$/desktop/view",
            "/api/v1/../_desktop/v1/save",
            "/api/v1/datasets/x%2f../query",
            "//example.org/api/v1/server",
            "/api/v1/auth/token",
            "/api/v1/unknown",
            "/x/unrecognized",
            "/ui/",
            "/@draft/data",
            "/books@/data",
            "/books@a@b/data",
            "/api@draft/data",
            "/books@head/data",
            "/books@123/data",
            "/api/v1/datasets/books@draft/branches",
        ] {
            assert!(!allowed(&Method::GET, path), "{path}");
            assert!(!allowed(&Method::POST, path), "{path}");
        }
        assert!(allowed(&Method::POST, "/main/data"));
        assert!(allowed(&Method::GET, "/books@draft/query"));
        assert!(allowed(&Method::POST, "/books@draft/update"));
        assert!(allowed(&Method::PUT, "/books@draft/data"));
        assert!(allowed(&Method::GET, "/api/v1/datasets/main/live/ws"));
        assert!(!allowed(&Method::DELETE, "/api/v1/server"));
    }

    fn request(
        client: &reqwest::Client,
        server: &Server,
        method: Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        let session = &server.session;
        client
            .request(method, format!("{}{path}", session.origin))
            .header(header::ORIGIN, &session.origin)
            .bearer_auth(&session.token)
    }

    fn websocket_request(
        server: &Server,
    ) -> anyhow::Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
        let session = &server.session;
        let origin = &session.origin;
        let mut request = format!(
            "{}/api/v1/datasets/main/live/ws",
            origin.replace("http:", "ws:")
        )
        .into_client_request()?;
        request
            .headers_mut()
            .insert(header::ORIGIN, origin.parse()?);
        request.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            format!("sparkles, {}", session.token).parse()?,
        );
        Ok(request)
    }

    async fn json(response: reqwest::Response) -> anyhow::Result<serde_json::Value> {
        let status = response.status();
        let bytes = response.bytes().await?;
        anyhow::ensure!(
            status.is_success(),
            "{status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        Ok(serde_json::from_slice(&bytes)?)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preview_and_commit_a_branch_upload_through_the_shell() -> anyhow::Result<()> {
        use sparkles_runtime::state::{AppState, DbType};
        let dir = tempfile::tempdir()?;
        let state = Arc::new(AppState::new(
            dir.path(),
            Default::default(),
            Duration::from_secs(30),
        )?);
        state.create("books", DbType::Persistent)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let peer = sparkles_http::router(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
        let mut server = Server::start(Target::Remote(base), Router::new(), Router::new())?;
        let client = reqwest::Client::builder().no_proxy().build()?;
        let post = |path| request(&client, &server, Method::POST, path);
        let get = |path| request(&client, &server, Method::GET, path);
        let created = json(
            post("/api/v1/datasets/books/branches")
                .header(header::CONTENT_TYPE, "application/json")
                .body(r#"{"name":"review"}"#)
                .send()
                .await?,
        )
        .await?;
        let branch = created["id"].as_str().unwrap();
        let head = created["from"]["seq"].as_u64().unwrap();
        let owner = state.get("books").unwrap().store.dataset_id().to_string();
        let tag = format!("W/\"{branch}:{head}:ttl\"");
        let upload = |path| {
            post(path)
            .header(header::IF_MATCH, &tag)
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=part")
            .body(concat!(
                "--part\r\nContent-Disposition: form-data; name=\"file\"; filename=\"review.nt\"\r\n",
                "Content-Type: application/n-triples\r\n\r\n<urn:book> <urn:p> <urn:o> .\r\n--part--\r\n"
            ))
        };
        let check = |r: &reqwest::Response, seq: u64| {
            assert_eq!(r.status(), StatusCode::OK);
            let h = r.headers();
            assert_eq!(h["sparkles-dataset-id"], owner.as_str());
            assert_eq!(h["sparkles-branch"], "review");
            assert_eq!(h["sparkles-branch-id"], branch);
            assert_eq!(h["sparkles-commit"], seq.to_string());
        };
        // Use the header alone so dropping it would turn the preview into a write.
        let preview = upload("/books@review/upload?changes=10")
            .header("x-request-id", "upload:Review_42.1")
            .header("sparkles-dry-run", "true")
            .send()
            .await?;
        check(&preview, head);
        // The server echoes a valid request ID and generates one if absent.
        assert_eq!(preview.headers()["x-request-id"], "upload:Review_42.1");
        assert_eq!(preview.headers()["sparkles-dry-run"], "true");
        assert_eq!(preview.headers()["sparkles-dry-run-outcome"], "commit");
        let report = json(preview).await?;
        assert_eq!(report["wouldCommit"], true);
        assert_eq!(report["committed"], false);
        let ask =
            "/books@review/query?query=ASK%20%7B%3Curn:book%3E%20%3Curn:p%3E%20%3Curn:o%3E%7D";
        let query = || {
            get(ask)
                .header(header::ACCEPT, "application/sparql-results+json")
                .send()
        };
        assert_eq!(json(query().await?).await?["boolean"], false);
        let committed = upload("/books@review/upload?receipt=true")
            .header("sparkles-commit-message", "reviewed upload")
            .send()
            .await?;
        check(&committed, head + 1);
        assert!(!committed.headers().contains_key("sparkles-dry-run"));
        assert!(!committed.headers().contains_key("sparkles-dry-run-outcome"));
        let receipt = json(committed).await?;
        assert_eq!(receipt["datasetId"], owner);
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["commit"]["seq"], head + 1);
        assert_eq!(receipt["commit"]["parent"], head);
        assert_eq!(json(query().await?).await?["boolean"], true);
        let graph = get("/books@review/data?default")
            .header(header::ACCEPT, "text/turtle")
            .send()
            .await?;
        check(&graph, head + 1);
        assert!(graph.text().await?.contains("urn:book"));
        assert_eq!(state.get("books").unwrap().store.snapshot().len(), 0);
        assert_eq!(
            upload("/books@review/upload?receipt=true")
                .send()
                .await?
                .status(),
            StatusCode::PRECONDITION_FAILED
        );
        server.stop();
        server.completion(Duration::from_secs(5)).unwrap()?;
        task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn dropping_downstream_interrupts_idle_upstream_read() -> anyhow::Result<()> {
        let (started, reading) = tokio::sync::oneshot::channel();
        let (mut peer, data) = tokio::sync::oneshot::channel::<Vec<u8>>();
        let stream = futures_util::stream::once(async move {
            started.send(()).unwrap();
            data.await
        });
        let remote = axum::http::Response::new(reqwest::Body::wrap_stream(stream));
        let body = response_body(remote.into(), Arc::new(CancellationToken::new()));
        let limit = Duration::from_secs(5);
        tokio::time::timeout(limit, reading).await??;
        drop(body);
        tokio::time::timeout(limit, peer.closed()).await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn in_login_child(test: &str) -> anyhow::Result<bool> {
        // Run the real CLI storage API with an isolated config and no session
        // bus. Changing the parent process environment would race other tests.
        if std::env::var_os("SPARKLES_TEST_LOGIN_CHILD").is_none() {
            let home = tempfile::tempdir()?;
            let status = std::process::Command::new(std::env::current_exe()?)
                .env("SPARKLES_TEST_LOGIN_CHILD", "1")
                .env("XDG_CONFIG_HOME", home.path())
                .env(
                    "DBUS_SESSION_BUS_ADDRESS",
                    format!("unix:path={}/absent", home.path().display()),
                )
                .arg("--exact")
                .arg(format!("transport::tests::{test}"))
                .status()?;
            assert!(status.success());
            return Ok(false);
        }
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn logout_disconnects_upstream_with_stalled_reader() -> anyhow::Result<()> {
        use sparkles_client::credentials::{self, ServerCreds};
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::{TcpListener, TcpSocket},
            time::timeout,
        };
        if !in_login_child("logout_disconnects_upstream_with_stalled_reader")? {
            return Ok(());
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        credentials::save(
            &base,
            &ServerCreds {
                token: "first".into(),
                ..Default::default()
            },
            false,
        )?;
        let mut server = Server::start(Target::Remote(base.clone()), Router::new(), Router::new())?;
        let host = server.session.origin.strip_prefix("http://").unwrap();
        let socket = TcpSocket::new_v4()?;
        socket.set_recv_buffer_size(4096)?;
        let mut downstream = socket.connect(host.parse()?).await?;
        let request = format!(
            "GET /api/v1/server HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\n\r\n",
            server.session.token
        );
        downstream.write_all(request.as_bytes()).await?;

        // Never read from the shell. Wait for backpressure to reach the peer
        // before logging out, so the relay cannot rely on another body poll.
        let limit = Duration::from_secs(5);
        let (mut upstream, _) = timeout(limit, listener.accept()).await??;
        let mut headers = BufReader::new(&mut upstream).lines();
        while !timeout(limit, headers.next_line())
            .await??
            .unwrap()
            .is_empty()
        {}
        upstream
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
            .await?;
        let chunk = vec![0; 64 * 1024];
        timeout(limit, async {
            while let Ok(result) =
                timeout(Duration::from_millis(250), upstream.write_all(&chunk)).await
            {
                result?;
            }
            std::io::Result::Ok(())
        })
        .await??;
        credentials::forget(&base, "first")?;
        match timeout(limit, upstream.read(&mut [0]))
            .await
            .expect("upstream stayed open after logout")
        {
            Ok(0) => (),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => (),
            other => panic!("expected upstream disconnect, got {other:?}"),
        }
        drop(downstream);
        server.stop();
        server.completion(limit).unwrap()?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn windows_require_reconnect_after_cli_login_and_logout() -> anyhow::Result<()> {
        use sparkles_client::credentials::{self, ServerCreds};
        if !in_login_child("windows_require_reconnect_after_cli_login_and_logout")? {
            return Ok(());
        }
        let writes = Arc::new(Mutex::new(Vec::new()));
        let seen = writes.clone();
        let started = Arc::new(tokio::sync::Notify::new());
        let ready = started.clone();
        let peer = Router::new().fallback(move |req: Request| async move {
            if req.uri().path().ends_with("/live/ws") {
                let (mut parts, _) = req.into_parts();
                return WebSocketUpgrade::from_request_parts(&mut parts, &())
                    .await
                    .unwrap()
                    .on_upgrade(|mut socket| async move {
                        socket.send(Message::Text("ready".into())).await.unwrap();
                        let _ = socket.recv().await;
                    });
            }
            if req.uri().query() == Some("stream") {
                let stream =
                    futures_util::stream::once(async { Ok::<_, std::io::Error>("started") })
                        .chain(futures_util::stream::pending());
                return Response::new(Body::from_stream(stream));
            }
            if req.uri().query() == Some("pending") {
                ready.notify_one();
                std::future::pending::<()>().await;
            }
            if req.method() == Method::POST {
                seen.lock()
                    .unwrap()
                    .push(req.headers()[header::AUTHORIZATION].clone());
            }
            StatusCode::OK.into_response()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
        let connect = || Server::start(Target::Remote(base.clone()), Router::new(), Router::new());
        let login = |token: &str| {
            credentials::save(
                &base,
                &ServerCreds {
                    token: token.into(),
                    ..Default::default()
                },
                false,
            )
        };
        let client = reqwest::Client::builder().no_proxy().build()?;
        let write = |view: &Server| request(&client, view, Method::POST, "/books/update").send();
        login("first")?;
        let mut first = connect()?;
        let mut second = connect()?;
        assert_eq!(write(&first).await?.status(), 200);
        let (mut socket, _) = tokio_tungstenite::connect_async(websocket_request(&second)?).await?;
        assert_eq!(socket.next().await.unwrap()?.into_text()?, "ready");
        let pending =
            tokio::spawn(request(&client, &first, Method::GET, "/api/v1/server?pending").send());
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await?;
        login("second")?;
        let cancelled = tokio::time::timeout(Duration::from_secs(5), pending).await???;
        assert_eq!(cancelled.status(), 409);
        // A second window with only an idle WebSocket must also disconnect.
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), socket.next()).await?,
            None | Some(Err(_) | Ok(Frame::Close(_)))
        ));
        for view in [&first, &second] {
            let refused = write(view).await?;
            assert_eq!(refused.status(), 409);
            assert_eq!(
                refused.headers()["x-sparkles-desktop-error"],
                "login-changed"
            );
        }
        let mut refreshed = connect()?;
        for path in [
            "/api/v1/auth/me",
            "/api/v1/datasets",
            "/api/v1/datasets/books/branches",
        ] {
            assert_eq!(
                request(&client, &refreshed, Method::GET, path)
                    .send()
                    .await?
                    .status(),
                200
            );
        }
        assert_eq!(write(&refreshed).await?.status(), 200);
        let mut stream = request(&client, &refreshed, Method::GET, "/api/v1/server?stream")
            .send()
            .await?;
        assert_eq!(stream.chunk().await?.unwrap(), "started");
        credentials::forget(&base, "second")?;
        // No subsequent request may be needed to terminate the idle body.
        assert!(
            tokio::time::timeout(Duration::from_secs(5), stream.chunk())
                .await?
                .is_err()
        );
        assert_eq!(write(&refreshed).await?.status(), 409);
        login("second")?;
        assert_eq!(write(&refreshed).await?.status(), 409);
        assert_eq!(write(&first).await?.status(), 409);
        assert_eq!(*writes.lock().unwrap(), ["Bearer first", "Bearer second"]);
        credentials::forget(&base, "second")?;
        for view in [&mut first, &mut second, &mut refreshed] {
            view.stop();
            view.completion(Duration::from_secs(5)).unwrap()?;
        }
        task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn hostile_peer_cannot_reach_bridge_or_inherit_shell_state() -> anyhow::Result<()> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let peer = Router::new().fallback(move |req: Request| async move {
            seen.lock()
                .unwrap()
                .push((req.uri().clone(), req.headers().clone()));
            if req.uri().query() == Some("live") {
                let (mut parts, _) = req.into_parts();
                let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
                    .await
                    .unwrap();
                let mut reply = upgrade.on_upgrade(|mut socket| async move {
                    if let Some(Ok(message)) = socket.recv().await {
                        let _ = socket.send(message).await;
                    }
                });
                reply
                    .headers_mut()
                    .insert(header::SET_COOKIE, "stolen=yes".parse().unwrap());
                return reply;
            }
            let mut reply = Response::builder()
                .header(header::SET_COOKIE, "stolen=yes")
                .header("x-sparkles-desktop-error", "login-changed")
                .header("x-sparkles-capability", "untrusted")
                .header("x-request-id", "invalid peer id")
                .header(header::WWW_AUTHENTICATE, "Basic");
            match req.uri().query() {
                Some("redirect") => {
                    reply = reply
                        .status(307)
                        .header(header::LOCATION, "/_desktop/v1/save")
                }
                Some("script") => reply = reply.header(header::CONTENT_TYPE, "text/html"),
                Some("refuse") => reply = reply.status(403),
                _ => reply = reply.header(header::CONTENT_TYPE, "text/event-stream"),
            }
            reply.body(Body::from("data: hello\n\n")).unwrap()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/graphs", listener.local_addr()?);
        let task = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
        let mut server = Server::start(Target::Remote(base), Router::new(), Router::new())?;
        let session = &server.session;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        let origin = &session.origin;
        let get = |path: &str| {
            client
                .get(format!("{origin}{path}"))
                .bearer_auth(&session.token)
                .header(header::COOKIE, "private=value")
                .header("forwarded", "secret")
                .header("x-request-id", "invalid id")
                .header("x-sparkles-capability", "private")
        };
        assert_eq!(get("/_desktop/v1/instances").send().await?.status(), 403);
        assert_eq!(get("/_desktop/v1/other").send().await?.status(), 404);
        for (query, status) in [
            ("redirect", 502),
            ("script", 502),
            ("refuse", 403),
            ("stream", 200),
        ] {
            let r = get(&format!("/api/v1/server?{query}")).send().await?;
            assert_eq!(r.status(), status);
            assert!(!r.headers().contains_key(header::SET_COOKIE));
            assert!(!r.headers().contains_key("x-request-id"));
            assert!(!r.headers().contains_key(header::LOCATION));
            assert!(!r.headers().contains_key("x-sparkles-desktop-error"));
            assert!(!r.headers().contains_key("x-sparkles-capability"));
            assert!(!r.headers().contains_key(header::WWW_AUTHENTICATE));
            if status == 200 {
                assert_eq!(r.text().await?, "data: hello\n\n");
            }
        }
        let mut request = websocket_request(&server)?;
        assert!(
            tokio_tungstenite::connect_async(request.clone())
                .await
                .is_err()
        );
        *request.uri_mut() = format!("{}?live", request.uri()).parse()?;
        let (mut socket, handshake) = tokio_tungstenite::connect_async(request).await?;
        assert_eq!(
            handshake.headers()[header::SEC_WEBSOCKET_PROTOCOL],
            "sparkles"
        );
        assert!(!handshake.headers().contains_key(header::SET_COOKIE));
        socket.send(Frame::Text("hello".into())).await?;
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next()).await?;
        assert_eq!(frame.unwrap()?.into_text()?, "hello");
        drop(socket);
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 6);
            for (uri, headers) in calls.iter() {
                assert!(uri.path().starts_with("/graphs/api/v1/"));
                for key in [
                    "authorization",
                    "cookie",
                    "forwarded",
                    "x-request-id",
                    "sec-websocket-protocol",
                    "x-sparkles-capability",
                ] {
                    assert!(!headers.contains_key(key), "{key}");
                }
            }
        }
        server.stop();
        server.completion(Duration::from_secs(5)).unwrap()?;
        task.abort();
        Ok(())
    }
}
