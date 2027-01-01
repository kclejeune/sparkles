//! Opt-in C37 routes. Merge with the server router and drain the worker after
//! graceful HTTP shutdown. Both protocols run inside the normal auth middleware.
use crate::{Params, sparql};
use axum::extract::MatchedPath;
use axum::http::Uri;
use axum::{
    Extension, Router,
    body::{Body, HttpBody, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::{Next, from_fn, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::StreamExt;
use parking_lot::Mutex;
use sparkles::access::Graphs;
use sparkles_otel::{
    Collector, Error, Signal,
    ontology::TELEMETRY,
    proto::collector::{
        logs::v1::logs_service_server::LogsServiceServer,
        metrics::v1::metrics_service_server::MetricsServiceServer,
        trace::v1::trace_service_server::TraceServiceServer,
    },
    tonic::Status,
};
pub use sparkles_otel::{Config, Worker};
use sparkles_runtime::{
    auth::{Endpoint, Level, Principal},
    compress::{is_length_limit, limit_decompressed, mark_encoded},
    replication::admin::write_fence_error,
    state::AppState,
};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tower::ServiceExt;
use tower_http::decompression::RequestDecompressionLayer;

/// Template of the catalogued SPARQL update operation whose policy covers exports.
/// The private authorization router matches it but never serves a client update.
const UPDATE: &str = "/{ds}/update";
/// Compression flag and message length in front of a gRPC message.
const GRPC_PREFIX: usize = 5;

#[derive(Default)]
pub struct Otlp {
    pub enabled: bool,
    pub grpc: bool,
    pub dataset: String,
    /// Kind-qualified C09 identity, such as user:collector.
    pub principal: String,
    pub source: String,
    pub config: Config,
}

#[derive(Clone)]
struct Receiver {
    dataset: String,
    identity: String,
    author: Arc<Mutex<Option<Principal>>>,
    collector: Collector,
    payload: usize,
    decode: Arc<Semaphore>,
}

fn busy() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "1")],
    )
        .into_response()
}

/// Answer a body failure in the protocol that the exporter speaks.
fn refuse(grpc: bool, code: StatusCode) -> Response {
    if !grpc {
        return code.into_response();
    }
    match code {
        StatusCode::PAYLOAD_TOO_LARGE => {
            Status::resource_exhausted("OTLP request exceeds the payload limit")
        }
        StatusCode::REQUEST_TIMEOUT => {
            Status::deadline_exceeded("OTLP request body transfer timed out")
        }
        _ => Status::invalid_argument("incomplete OTLP request body"),
    }
    .into_http::<Body>()
}

fn body_error(e: axum::Error) -> StatusCode {
    if is_length_limit(&e) {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::BAD_REQUEST
    }
}

/// Collect a body of at most `limit` bytes. A gRPC body is refused as soon as the
/// length in front of a message shows that the message would end past the limit.
async fn collect(grpc: bool, limit: usize, body: Body) -> Result<Body, StatusCode> {
    let mut chunks = body.into_data_stream();
    let mut bytes = Vec::new();
    // Offset of the next gRPC message prefix.
    let mut prefix = 0;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(body_error)?;
        if chunk.len() > limit - bytes.len() {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
        while grpc && let Some(&[_, a, b, c, d]) = bytes.get(prefix..prefix + GRPC_PREFIX) {
            let message = u32::from_be_bytes([a, b, c, d]) as usize;
            prefix = (prefix + GRPC_PREFIX).saturating_add(message);
            if prefix > limit {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
        }
    }
    Ok(bytes.into())
}

impl Receiver {
    /// Collect the whole encoded body under the OTLP limit. A gRPC body may hold
    /// several messages, so the limit covers one message and its prefix in total.
    async fn body(
        &self,
        st: &AppState,
        grpc: bool,
        headers: &HeaderMap,
        body: Body,
    ) -> Result<Body, StatusCode> {
        let limit = self.payload + if grpc { GRPC_PREFIX } else { 0 };
        // A body of unknown size can still carry a declared length.
        let declared = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .unwrap_or(0);
        if declared.max(body.size_hint().lower()) > limit as u64 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        // The body bypasses the server's transfer timer, and it holds the only slot.
        let wait = st
            .stream_transfer_timeout
            .map_or(st.stream_idle_timeout, |t| t.min(st.stream_idle_timeout));
        tokio::time::timeout(wait, collect(grpc, limit, body))
            .await
            .unwrap_or(Err(StatusCode::REQUEST_TIMEOUT))
    }

    async fn guard(&self, st: &AppState, p: Principal, req: Request, next: Next) -> Response {
        if p.identity().is_none() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let scoped = p.view(&self.dataset, Endpoint::Update).is_some_and(|g| {
            let Graphs::Only(rule) = &g.write else {
                return false;
            };
            !rule.default_graph
                && !rule.blank_nodes
                && rule.patterns.is_empty()
                && rule.iris == [TELEMETRY]
                && g.writable_iri(TELEMETRY)
        });
        if p.identity() != Some(self.identity.as_str())
            || st.read_only
            || !p.can_at(&self.dataset, Endpoint::Update, Level::Write)
            || !scoped
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if !st.access_current(&p) || write_fence_error(st, &self.dataset).is_some() {
            return busy();
        }
        // No writer remains, so do not read a payload that cannot be committed.
        if !self.collector.is_available() {
            return busy();
        }
        // Bound concurrent body collection and decoding, including gRPC framing.
        let Ok(_slot) = self.decode.try_acquire() else {
            return busy();
        };
        *self.author.lock() = Some(p);
        let grpc = req.uri().path().starts_with("/opentelemetry.proto.");
        let (head, body) = req.into_parts();
        match self.body(st, grpc, &head.headers, body).await {
            Ok(body) => next.run(Request::from_parts(head, body)).await,
            Err(code) => refuse(grpc, code),
        }
    }

    async fn http(&self, signal: Signal, req: Request) -> Response {
        let media = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let json = match media.as_str() {
            "application/json" => true,
            "application/x-protobuf" => false,
            _ => return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
        };
        // The decoded body has the same limit as the encoded one. A compressed body is
        // also held to the server's limit by the layer inside the decompression.
        let bytes = match to_bytes(req.into_body(), self.payload).await {
            Ok(bytes) => bytes,
            Err(e) => return body_error(e).into_response(),
        };
        match self.collector.export(signal, json, &bytes) {
            Ok(response) => ([(header::CONTENT_TYPE, media)], response).into_response(),
            Err(Error::Invalid) => StatusCode::BAD_REQUEST.into_response(),
            Err(_) => busy(),
        }
    }
}

/// Reserve the staging and decoding budgets before exposing any routes. Each
/// installation targets a single authenticated source and a fixed store identity.
pub fn routes(st: Arc<AppState>, opts: Otlp) -> anyhow::Result<(Router, Option<Worker>)> {
    if !opts.enabled {
        return Ok((Router::new(), None));
    }
    anyhow::ensure!(
        st.auth.is_some() && !st.read_only && !opts.principal.is_empty(),
        "OTLP requires authentication and a writable server"
    );
    anyhow::ensure!(
        (1..=128).contains(&opts.source.len())
            && opts
                .source
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)),
        "invalid OTLP write source"
    );
    let ds = st
        .get(&opts.dataset)
        .ok_or_else(|| anyhow::anyhow!("OTLP dataset unavailable"))?;
    anyhow::ensure!(
        ds.store.is_persistent(),
        "OTLP requires a persistent dataset"
    );
    let branch = ds.store.branch_id();
    let payload = opts.config.payload;
    let budget = opts
        .config
        .capacity
        .saturating_mul(2)
        .saturating_add(payload.saturating_mul(128)) as u64;
    let reservation = if let Some(pool) = st.catalog.pool() {
        anyhow::ensure!(budget < pool.capacity(), "OTLP exceeds server memory");
        Some(
            pool.try_grant(budget)
                .ok_or_else(|| anyhow::anyhow!("OTLP memory unavailable"))?,
        )
    } else {
        None
    };
    let mut headers = HeaderMap::new();
    headers.insert("sparkles-write-source", opts.source.parse()?);
    let author = Arc::new(Mutex::new(None::<Principal>));
    let current = author.clone();
    let target = opts.dataset.clone();
    let server = st.clone();
    let (collector, worker) = Collector::start(opts.config, move |update| {
        let _lease = &reservation;
        let st = server.clone();
        let p = current.lock().clone();
        let headers = headers.clone();
        let ds = st.get(&target);
        async move {
            let p = p.ok_or(Error::Commit)?;
            let ds = ds.ok_or(Error::Commit)?;
            if ds.store.branch_id() != branch
                || !st.access_current(&p)
                || write_fence_error(&st, &ds.name).is_some()
            {
                return Err(Error::Commit);
            }
            let response = sparql::execute_update(
                st,
                ds,
                p,
                Params::default(),
                headers,
                update,
                false,
                |_| Ok(()),
            )
            .await
            .map_err(|_| Error::Commit)?;
            if response.status().is_success() {
                Ok(())
            } else {
                Err(Error::Commit)
            }
        }
    })
    .map_err(|_| anyhow::anyhow!("invalid OTLP configuration"))?;
    let receiver = Receiver {
        dataset: opts.dataset,
        identity: opts.principal,
        author,
        collector: collector.clone(),
        payload,
        decode: Arc::new(Semaphore::new(1)),
    };
    let mut router = Router::new();
    for (path, signal) in [
        ("/v1/traces", Signal::Traces),
        ("/v1/logs", Signal::Logs),
        ("/v1/metrics", Signal::Metrics),
    ] {
        let rx = receiver.clone();
        router = router.route(
            path,
            post(move |req: Request| async move { rx.http(signal, req).await }),
        );
    }
    // The body skips the server's decompression layer together with its read-ahead.
    // A decoded body stops at the smaller of the OTLP and server limits.
    let decoded = st
        .limits
        .max_decompressed_bytes
        .map_or(payload as u64, |max| max.min(payload as u64));
    router = router
        .route_layer(from_fn_with_state(Some(decoded), limit_decompressed))
        .route_layer(RequestDecompressionLayer::new())
        .route_layer(from_fn(mark_encoded));
    if opts.grpc {
        router = router
            .route_service(
                "/opentelemetry.proto.collector.trace.v1.TraceService/Export",
                TraceServiceServer::new(collector.clone()).max_decoding_message_size(payload),
            )
            .route_service(
                "/opentelemetry.proto.collector.logs.v1.LogsService/Export",
                LogsServiceServer::new(collector.clone()).max_decoding_message_size(payload),
            )
            .route_service(
                "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export",
                MetricsServiceServer::new(collector).max_decoding_message_size(payload),
            );
    }
    // C09 defaults uncatalogued routes to server-admin. Treat these exports as
    // writes to the fixed dataset through the catalogued update action, including
    // its CSRF, rate, memory, residency and replication checks. This private
    // router can only resume the selected OTLP handler, never execute client SPARQL.
    // It sees the request head alone. The update layers would otherwise read ahead to
    // the general update limit before the OTLP slot and payload limit apply.
    let target = format!(
        "/{}/update",
        percent_encoding::utf8_percent_encode(
            &receiver.dataset,
            percent_encoding::NON_ALPHANUMERIC
        )
    )
    .parse::<axum::http::uri::PathAndQuery>()?;
    let server = st.clone();
    let authorize = Router::new().route(
        UPDATE,
        post(
            move |Extension(p): Extension<Principal>, mut req: Request| {
                let rx = receiver.clone();
                let st = server.clone();
                async move {
                    let export = req.extensions_mut().remove::<Export>();
                    let Some((req, next)) = export.and_then(|e| e.0.lock().take()) else {
                        return StatusCode::FORBIDDEN.into_response();
                    };
                    rx.guard(&st, p, req, next).await
                }
            },
        ),
    );
    let cors = sparkles_runtime::auth::cors_layer(&st, vec![header::RETRY_AFTER]);
    let authorize = crate::server_layers(st, authorize, cors, false);
    let router = router.route_layer(from_fn(move |req: Request, next: Next| {
        let authorize = authorize.clone();
        let target = target.clone();
        async move {
            let (mut head, body) = req.into_parts();
            let export = Request::from_parts(head.clone(), body);
            let mut parts = head.uri.into_parts();
            parts.path_and_query = Some(target);
            head.uri = Uri::from_parts(parts).expect("valid dataset update path");
            for name in [
                header::CONTENT_LENGTH,
                header::CONTENT_ENCODING,
                header::TRANSFER_ENCODING,
            ] {
                head.headers.remove(name);
            }
            head.extensions.remove::<MatchedPath>();
            head.extensions
                .insert(Export(Arc::new(Mutex::new(Some((export, next))))));
            authorize
                .oneshot(Request::from_parts(head, Body::empty()))
                .await
                .unwrap()
        }
    }));
    Ok((router, Some(worker)))
}

/// The original request, taken once the update policy admits its head.
#[derive(Clone)]
struct Export(Arc<Mutex<Option<(Request, Next)>>>);

#[cfg(test)]
mod tests;
