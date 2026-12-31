//! Fixed-base relay. Build both messages from scratch. In particular a remote
//! Location, Set-Cookie, script, or WebSocket subprotocol never reaches the shell.
use axum::{
    Router,
    body::Body,
    extract::{
        FromRequestParts, Request, State,
        ws::{Message, WebSocketUpgrade},
    },
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use sparkles_runtime::http::catalog;
use tokio_tungstenite::{
    Connector,
    tungstenite::{Message as Frame, client::IntoClientRequest},
};

#[derive(Clone)]
struct Relay {
    base: String,
    http: reqwest::Client,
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
    Ok(Router::new()
        .fallback(relay)
        .with_state(Relay { base, http }))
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
                "{ds}" => {
                    sparkles_runtime::state::valid_name(value)
                        && !matches!(value, "ui" | "api" | "$")
                }
                _ if pattern.starts_with('{') => !value.is_empty(),
                _ => value == pattern,
            }
        }) && parts.next().is_none()
    })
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
    let base = relay.base;
    let Ok(Ok(login)) =
        tokio::task::spawn_blocking(move || sparkles_client::credentials::saved(&base)).await
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    send(&relay.http, req, url, login.map(|c| c.token), ws)
        .await
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

async fn send(
    http: &reqwest::Client,
    req: Request,
    url: String,
    token: Option<String>,
    ws: bool,
) -> anyhow::Result<Response> {
    if ws {
        let (mut parts, _) = req.into_parts();
        let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
            return Ok(StatusCode::BAD_REQUEST.into_response());
        };
        let mut offer = url.replacen("http", "ws", 1).into_client_request()?;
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
        let (mut upstream, _) = match result {
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status().is_client_error() => {
                return Ok(r.status().into_response());
            }
            other => other?,
        };
        return Ok(upgrade.on_upgrade(move |mut shell| async move {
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
        }));
    }
    let mut builder = http.request(req.method().clone(), url);
    for name in [
        "accept",
        "content-type",
        "if-match",
        "if-none-match",
        "range",
        "prefer",
        "idempotency-key",
        "x-sparkles-branch",
    ] {
        if let Some(value) = req.headers().get(name) {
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
    for name in [
        "etag",
        "content-range",
        "content-disposition",
        "retry-after",
        "x-request-id",
        "x-sparkles-revision",
    ] {
        if let Some(v) = remote.headers().get(name) {
            response = response.header(name, v);
        }
    }
    Ok(response.body(Body::from_stream(remote.bytes_stream()))?)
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
        ] {
            assert!(!allowed(&Method::GET, path), "{path}");
            assert!(!allowed(&Method::POST, path), "{path}");
        }
        assert!(allowed(&Method::POST, "/main/data"));
        assert!(allowed(&Method::GET, "/api/v1/datasets/main/live/ws"));
        assert!(!allowed(&Method::DELETE, "/api/v1/server"));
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
            let mut reply = Response::builder().header(header::SET_COOKIE, "stolen=yes");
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
            assert!(!r.headers().contains_key(header::LOCATION));
            if status == 200 {
                assert_eq!(r.text().await?, "data: hello\n\n");
            }
        }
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
