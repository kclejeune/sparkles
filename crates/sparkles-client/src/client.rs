//! `Client`: the HTTP client, authentication, retries, deadlines and cancellation that
//! every call goes through.

use crate::body::{RdfBody, UploadPart};
use crate::credentials;
use crate::error::{Error, Result, StatusCause, StatusError};
use crate::input::Source;
use crate::pace::{RateLimitPolicy, RateLimits, Route};
use crate::retry::{self, RetryPolicy};
use crate::routes::{self, Op};
use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode, Url};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// A source of bearer tokens, for OIDC access tokens that expire. The client asks for a
/// token before each request (`refresh == false`) and once more with `refresh == true`
/// after a read receives a `401`, then retries the read with the new token. A call with
/// `no_retry` or a one-shot body returns the `401` instead.
pub trait TokenSource: Send + Sync + 'static {
    fn token(&self, refresh: bool) -> Pin<Box<dyn Future<Output = Result<String>> + Send + '_>>;
}

#[derive(Clone)]
pub(crate) enum Auth {
    None,
    Basic(String),
    Bearer(String),
    Source(Arc<dyn TokenSource>),
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Auth::None => "None",
            Auth::Basic(_) => "Basic(…)",
            Auth::Bearer(_) => "Bearer(…)",
            Auth::Source(_) => "Source(…)",
        })
    }
}

/// The options every call takes: a deadline, a cancellation token, extra headers, and
/// whether to retry. They are part of each options type ([`QueryOptions`](crate::QueryOptions),
/// [`WriteOptions`](crate::WriteOptions), …) through its `deadline`, `cancel`, `header`
/// and `no_retry` methods.
#[derive(Clone, Debug, Default)]
pub struct CallOptions {
    pub(crate) deadline: Option<Duration>,
    pub(crate) idle: Option<Duration>,
    pub(crate) cancel: Option<CancellationToken>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) no_retry: bool,
    pub(crate) replay_limit: Option<u64>,
}

/// Adds the [`CallOptions`] builder methods to an options type with a `call` field.
macro_rules! call_options {
    ($t:ty) => {
        impl $t {
            /// A client-side limit on the whole call: the attempts, the waits between them
            /// and reading the response body.
            pub fn deadline(mut self, d: std::time::Duration) -> Self {
                self.call.deadline = Some(d);
                self
            }
            /// Limit the wait for the next response chunk. Consumer time between reads
            /// does not count against this limit. The overall deadline still applies.
            pub fn transfer_idle_timeout(mut self, idle: std::time::Duration) -> Self {
                self.call.idle = Some(idle);
                self
            }
            /// Ends the call, or the stream of its results, when the token is cancelled.
            pub fn cancel(mut self, token: tokio_util::sync::CancellationToken) -> Self {
                self.call.cancel = Some(token);
                self
            }
            /// An extra request header.
            pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
                self.call.headers.push((name.into(), value.into()));
                self
            }
            /// Do not retry this call, whatever the client's policy.
            pub fn no_retry(mut self) -> Self {
                self.call.no_retry = true;
                self
            }
        }
    };
}
pub(crate) use call_options;

/// A request body.
#[derive(Clone, Debug)]
pub(crate) enum ReqBody {
    None,
    Data {
        source: Source,
        content_type: String,
        encoding: Option<&'static str>,
    },
    Form(Vec<(String, String)>),
    Multipart(Vec<UploadPart>),
}

impl From<RdfBody> for ReqBody {
    fn from(b: RdfBody) -> ReqBody {
        ReqBody::Data {
            content_type: b.media.to_string(),
            source: b.source,
            encoding: b.encoding,
        }
    }
}

impl ReqBody {
    pub(crate) fn text(content_type: &str, s: impl Into<String>) -> ReqBody {
        ReqBody::Data {
            source: Source::Bytes(Bytes::from(s.into())),
            content_type: content_type.into(),
            encoding: None,
        }
    }

    pub(crate) fn json(v: &serde_json::Value) -> ReqBody {
        ReqBody::text("application/json", v.to_string())
    }
}

/// One call, before it is sent.
#[derive(Debug)]
pub(crate) struct Req {
    pub method: Method,
    pub url: Url,
    /// The Sparkles operation, which bounds the parameters and headers in debug builds.
    pub op: Option<&'static Op>,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub accept: Option<&'static str>,
    pub body: ReqBody,
    /// Read-only operations, including queries sent by POST.
    pub safe: bool,
    pub call: CallOptions,
}

impl Req {
    pub(crate) fn new(method: Method, url: Url) -> Req {
        let safe = matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
        Req {
            method,
            url,
            op: None,
            query: Vec::new(),
            headers: Vec::new(),
            accept: None,
            body: ReqBody::None,
            safe,
            call: CallOptions::default(),
        }
    }

    pub(crate) fn param(&mut self, k: &str, v: impl Into<String>) -> &mut Self {
        if let Some(op) = self.op {
            debug_assert!(
                op.query.contains(&k),
                "{}: query parameter {k} is not in the operation table",
                op.id
            );
        }
        self.query.push((k.to_string(), v.into()));
        self
    }

    /// A dataset@branch handle may already have selected the branch in the URL.
    pub(crate) fn select_branch(&mut self, branch: &str) -> Result<()> {
        if let Some((_, selected)) = self.url.query_pairs().find(|(key, _)| key == "branch") {
            if selected != branch {
                return Err(Error::config("branch option conflicts with dataset@branch"));
            }
        } else {
            self.param("branch", branch);
        }
        Ok(())
    }

    pub(crate) fn header(&mut self, k: &str, v: impl Into<String>) -> &mut Self {
        if let Some(op) = self.op {
            debug_assert!(
                op.headers.iter().any(|h| h.eq_ignore_ascii_case(k)),
                "{}: header {k} is not in the operation table",
                op.id
            );
        }
        self.headers.push((k.to_string(), v.into()));
        self
    }

    pub(crate) fn body(&mut self, b: ReqBody) -> &mut Self {
        if let (Some(op), ReqBody::Data { content_type, .. }) = (self.op, &b) {
            debug_assert!(
                op.body.contains(&content_type.as_str()),
                "{}: body {content_type} is not in the operation table",
                op.id
            );
        }
        self.body = b;
        self
    }

    fn is_dry_run(&self) -> bool {
        self.query.iter().any(|(k, v)| k == "dryRun" && v == "true")
    }
}

/// A response with a success status, and what the body stream needs.
pub(crate) struct Resp {
    pub response: reqwest::Response,
    pub cancel: Option<CancellationToken>,
    pub deadline: Option<Duration>,
    /// When `deadline` passes.
    pub end: Option<Instant>,
    pub idle: Option<Duration>,
}

pub(crate) struct Inner {
    pub http: reqwest::Client,
    read_only: bool,
    pub base: Option<Url>,
    pub auth: Auth,
    pub retry: RetryPolicy,
    rate_limits: Option<RateLimits>,
    pub insecure_http: bool,
    pub timeout: Option<Duration>,
}

/// A client of a Sparkles server, or of plain SPARQL endpoints. It holds the HTTP
/// connection pool, the credentials and the retry policy; clones share them.
#[derive(Clone)]
pub struct Client {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.inner.base.as_ref().map(Url::as_str))
            .field("auth", &self.inner.auth)
            .field("retry", &self.inner.retry)
            .field(
                "rate_limit",
                &self.inner.rate_limits.as_ref().map(|limits| &limits.policy),
            )
            .finish()
    }
}

/// Builds a [`Client`].
#[derive(Default)]
pub struct ClientBuilder {
    base: Option<String>,
    auth: Option<Auth>,
    saved: bool,
    retry: Option<RetryPolicy>,
    rate_limit: Option<RateLimitPolicy>,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    insecure_http: bool,
    user_agent: Option<String>,
    headers: Vec<(String, String)>,
    http: Option<HttpConfig>,
    tls: Option<sparkles_tls::ClientTls>,
}

enum HttpConfig {
    Prebuilt(reqwest::Client),
    Builder(Box<reqwest::ClientBuilder>),
}

fn build_http(builder: reqwest::ClientBuilder) -> Result<reqwest::Client> {
    // Only send_inner may decide to submit a write a second time.
    builder
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|e| Error::config(format!("building the HTTP client: {e}")))
}

impl ClientBuilder {
    /// A builder without a server URL, for plain endpoints only.
    pub fn new() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// The Sparkles server's base URL, such as `https://sparql.example.org` or
    /// `http://localhost:3030`. A path is kept (`https://host/sparkles`).
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base = Some(url.into());
        self
    }

    /// HTTP Basic credentials (RFC 7617). An API token works as the password.
    pub fn basic_auth(mut self, user: impl AsRef<str>, password: impl AsRef<str>) -> Self {
        use base64_lite::encode;
        let creds = encode(format!("{}:{}", user.as_ref(), password.as_ref()).as_bytes());
        self.auth = Some(Auth::Basic(format!("Basic {creds}")));
        self
    }

    /// A bearer token (RFC 6750): an API token (`spk_…`) or an OIDC access token.
    pub fn bearer_token(mut self, token: impl Into<String>) -> Self {
        self.auth = Some(Auth::Bearer(token.into()));
        self
    }

    /// Bearer tokens from a source that can refresh them after a read returns `401`.
    pub fn token_source(mut self, source: impl TokenSource) -> Self {
        self.auth = Some(Auth::Source(Arc::new(source)));
        self
    }

    /// The token `sparkles auth login` saved for the base URL, or `SPARKLES_TOKEN` when it
    /// is set. Without either, requests go without credentials. The TLS profile and the
    /// client certificate come from the `SPARKLES_TLS_*` variables unless [`Self::tls`]
    /// gives them.
    pub fn saved_credentials(mut self) -> Self {
        self.saved = true;
        self
    }

    /// The retry policy (default: [`RetryPolicy::default`]).
    pub fn retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// Wait out the server's rate limits under this policy. Without one, a `429` counts
    /// against the retry policy like any other refusal and no request is held back.
    pub fn rate_limit(mut self, policy: RateLimitPolicy) -> Self {
        self.rate_limit = Some(policy);
        self
    }

    /// A default deadline for every call (default: none, as queries may run long).
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }

    /// How long to wait for a connection (default 30 s).
    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = Some(d);
        self
    }

    /// Allow credentials over plain http to a host other than localhost.
    pub fn allow_insecure_http(mut self) -> Self {
        self.insecure_http = true;
        self
    }

    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }

    /// A header sent with every request.
    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// The TLS profile and the client certificate (default: TLS 1.3 with a post-quantum
    /// hybrid key exchange, and no certificate). A client given with
    /// [`Self::http_client`] or [`Self::http_client_builder`] has its own.
    pub fn tls(mut self, tls: sparkles_tls::ClientTls) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Use a prebuilt reqwest client for reads. Its redirect policy cannot be
    /// changed or verified, so writes require [`Self::http_client_builder`].
    /// The supplied client provides its own connection settings and headers.
    pub fn http_client(mut self, http: reqwest::Client) -> Self {
        self.http = Some(HttpConfig::Prebuilt(http));
        self
    }

    /// Supply custom proxy, TLS, pool and header settings for reads and writes.
    /// Sparkles disables automatic redirects and handles retries itself.
    pub fn http_client_builder(mut self, builder: reqwest::ClientBuilder) -> Self {
        self.http = Some(HttpConfig::Builder(Box::new(builder)));
        self
    }

    pub fn build(self) -> Result<Client> {
        let base = match &self.base {
            Some(b) => {
                let normalized = credentials::normalize(b, true)?;
                Some(
                    Url::parse(&format!("{normalized}/"))
                        .map_err(|e| Error::config(format!("invalid URL '{b}': {e}")))?,
                )
            }
            None => None,
        };
        let mut auth = self.auth.unwrap_or(Auth::None);
        if self.saved && matches!(auth, Auth::None) {
            let token = match std::env::var("SPARKLES_TOKEN")
                .ok()
                .filter(|t| !t.is_empty())
            {
                Some(t) => Some(t),
                None => match &self.base {
                    Some(b) => {
                        credentials::saved(&credentials::normalize(b, true)?)?.map(|c| c.token)
                    }
                    None => None,
                },
            };
            if let Some(t) = token {
                auth = Auth::Bearer(t);
            }
        }
        if let Some(b) = &base {
            check_insecure(b, &auth, self.insecure_http)?;
        }
        let (http, read_only) = match self.http {
            Some(HttpConfig::Prebuilt(client)) => (client, true),
            Some(HttpConfig::Builder(builder)) => (build_http(*builder)?, false),
            None => {
                let mut headers = HeaderMap::new();
                for (k, v) in &self.headers {
                    headers.insert(
                        HeaderName::from_bytes(k.as_bytes())
                            .map_err(|e| Error::config(format!("header {k}: {e}")))?,
                        HeaderValue::from_str(v)
                            .map_err(|e| Error::config(format!("header {k}: {e}")))?,
                    );
                }
                let tls = match self.tls {
                    Some(tls) => Ok(tls.config()),
                    None if self.saved => sparkles_tls::client::ambient_config(),
                    None => sparkles_tls::ClientOptions::default()
                        .load()
                        .map(|tls| tls.config()),
                };
                let builder = reqwest::Client::builder()
                    .tls_backend_preconfigured(tls.map_err(|e| Error::config(e.to_string()))?)
                    .connect_timeout(self.connect_timeout.unwrap_or(Duration::from_secs(30)))
                    .user_agent(self.user_agent.unwrap_or_else(|| {
                        concat!("sparkles-client/", env!("CARGO_PKG_VERSION")).into()
                    }))
                    .default_headers(headers);
                (build_http(builder)?, false)
            }
        };
        Ok(Client {
            inner: Arc::new(Inner {
                http,
                read_only,
                base,
                auth,
                retry: self.retry.unwrap_or_default(),
                rate_limits: self.rate_limit.map(RateLimits::new),
                insecure_http: self.insecure_http,
                timeout: self.timeout,
            }),
        })
    }
}

/// Refuse credentials over plain http to a host other than loopback.
pub(crate) fn check_insecure(url: &Url, auth: &Auth, allowed: bool) -> Result<()> {
    let host = url.host_str().unwrap_or_default();
    if url.scheme() == "http"
        && !credentials::is_loopback(host)
        && !allowed
        && !matches!(auth, Auth::None)
    {
        return Err(Error::config(format!(
            "refusing to send credentials over plain http to {host} (use https, or allow_insecure_http)"
        )));
    }
    Ok(())
}

impl Client {
    /// A client of the Sparkles server at `base_url`, without credentials.
    pub fn new(base_url: impl Into<String>) -> Result<Client> {
        ClientBuilder::new().base_url(base_url).build()
    }

    /// A builder for a client of the Sparkles server at `base_url`.
    pub fn builder(base_url: impl Into<String>) -> ClientBuilder {
        ClientBuilder::new().base_url(base_url)
    }

    /// The server and token the CLI's `--server` would use: `SPARKLES_SERVER`, else the
    /// default server of the credentials file; `SPARKLES_TOKEN`, else the saved token.
    pub fn from_env() -> Result<Client> {
        let server = match std::env::var("SPARKLES_SERVER")
            .ok()
            .filter(|s| !s.is_empty())
        {
            Some(s) => s,
            None => credentials::default_server()?.ok_or_else(|| {
                Error::config("no server: set SPARKLES_SERVER, or run sparkles auth login")
            })?,
        };
        ClientBuilder::new()
            .base_url(server)
            .saved_credentials()
            .build()
    }

    /// The server's base URL, with a trailing slash.
    pub fn base_url(&self) -> Option<&Url> {
        self.inner.base.as_ref()
    }

    /// The URL of a Sparkles operation with its path parameters.
    pub(crate) fn op_url(&self, op: &Op, params: &[(&str, &str)]) -> Result<Url> {
        let base = self.inner.base.as_ref().ok_or_else(|| {
            Error::config("this client has no server URL (use Client::builder(url))")
        })?;
        let path = op.fill(params).map_err(Error::Config)?;
        base.join(path.trim_start_matches('/'))
            .map_err(|e| Error::config(format!("{}: {e}", op.id)))
    }

    /// A request for a Sparkles operation.
    pub(crate) fn op_req(&self, op: &'static Op, params: &[(&str, &str)]) -> Result<Req> {
        let mut r = Req::new(op.method.clone(), self.op_url(op, params)?);
        r.op = Some(op);
        Ok(r)
    }

    async fn auth_header(&self, refresh: bool) -> Result<Option<String>> {
        Ok(match &self.inner.auth {
            Auth::None => None,
            Auth::Basic(h) => Some(h.clone()),
            Auth::Bearer(t) => Some(format!("Bearer {t}")),
            Auth::Source(s) => Some(format!("Bearer {}", s.token(refresh).await?)),
        })
    }

    async fn build(
        &self,
        r: &Req,
        auth: Option<&str>,
        end: Option<Instant>,
    ) -> Result<reqwest::Request> {
        let mut url = r.url.clone();
        if !r.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&r.query);
        }
        let mut b = self.inner.http.request(r.method.clone(), url);
        if let Some(a) = auth {
            b = b.header(reqwest::header::AUTHORIZATION, a);
        }
        if let Some(a) = r.accept {
            b = b.header(reqwest::header::ACCEPT, a);
        }
        for (k, v) in r.headers.iter().chain(&r.call.headers) {
            b = b.header(k.as_str(), v.as_str());
        }
        b = match &r.body {
            ReqBody::None => b,
            ReqBody::Data {
                source,
                content_type,
                encoding,
            } => {
                let (body, len) = source.clone().into_body().await?;
                let mut b = b
                    .header(reqwest::header::CONTENT_TYPE, content_type.as_str())
                    .body(body);
                if let Some(len) = len {
                    b = b.header(reqwest::header::CONTENT_LENGTH, len);
                }
                if let Some(e) = encoding {
                    b = b.header(reqwest::header::CONTENT_ENCODING, *e);
                }
                b
            }
            ReqBody::Form(pairs) => {
                let body = url::form_urlencoded_serialize(pairs);
                b.header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(body)
            }
            ReqBody::Multipart(parts) => {
                let mut form = reqwest::multipart::Form::new();
                for p in parts {
                    let field = p.field.clone();
                    form = form.part(field, p.clone().into_part().await?);
                }
                b.multipart(form)
            }
        };
        // Opening upload files can itself block. Charge it before starting reqwest's
        // timer, which continues through consumption of the response body.
        if let Some(end) = end {
            b = b.timeout(end.saturating_duration_since(Instant::now()));
        }
        b.build().map_err(|e| Error::Transport {
            url: r.url.to_string(),
            source: e,
        })
    }

    /// Send a request, retrying as the policy and the response allow. Returns the
    /// response when its status is 2xx or 304.
    pub(crate) async fn send(&self, mut r: Req) -> Result<Resp> {
        let deadline = r.call.deadline.or(self.inner.timeout);
        let cancel = r.call.cancel.clone();
        let start = Instant::now();
        let end = deadline
            .map(|d| {
                start
                    .checked_add(d)
                    .ok_or_else(|| Error::config("deadline is too large"))
            })
            .transpose()?;
        if r.call
            .idle
            .is_some_and(|d| d.is_zero() || start.checked_add(d).is_none())
        {
            return Err(Error::config(
                "transfer idle timeout must be positive and representable",
            ));
        }
        let fut = async {
            let send = self.send_inner(&mut r, deadline, end);
            if let (Some(end), Some(limit)) = (end, deadline) {
                if limit.is_zero() {
                    return Err(Error::Deadline(limit));
                }
                tokio::time::timeout_at(end.into(), send)
                    .await
                    .map_err(|_| Error::Deadline(limit))?
            } else {
                send.await
            }
        };
        let res = match &cancel {
            Some(c) => tokio::select! {
                biased;
                _ = c.cancelled() => return Err(Error::Cancelled),
                res = fut => res,
            },
            None => fut.await,
        };
        let response = res?;
        Ok(Resp {
            response,
            cancel,
            deadline,
            end,
            idle: r.call.idle,
        })
    }

    /// [`send`](Self::send) a write. A server that does not know `dryRun` ignores it and
    /// commits, so a dry run is sent only once the server's description names the parameter
    /// on the write's own route. The call's deadline, cancellation and headers cover both
    /// requests.
    pub(crate) async fn send_write(&self, mut r: Req) -> Result<Resp> {
        if let Some(op) = r.op
            && r.is_dry_run()
        {
            let start = Instant::now();
            if !self.advertises_dry_run(op, r.call.clone()).await? {
                return Err(Error::config(
                    "the server does not advertise previews of this write, so it was not sent",
                ));
            }
            if let Some(limit) = r.call.deadline.or(self.inner.timeout) {
                let left = limit.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Err(Error::Deadline(limit));
                }
                r.call.deadline = Some(left);
            }
        }
        self.send(r).await
    }

    /// Whether the server's description has `op` and names `dryRun` among its query
    /// parameters.
    pub(crate) async fn advertises_dry_run(
        &self,
        op: &'static Op,
        call: CallOptions,
    ) -> Result<bool> {
        let doc = self.openapi(call).await?;
        let path = &doc["paths"][op.path];
        let shared = &doc["components"]["parameters"];
        let operation = &path[op.method.as_str().to_ascii_lowercase()];
        // the parameters of a path say nothing about an operation that it does not have
        if !operation.is_object() {
            return Ok(false);
        }
        Ok([&operation["parameters"], &path["parameters"]]
            .into_iter()
            .filter_map(|params| params.as_array())
            .flatten()
            .any(|p| {
                let p = p["$ref"]
                    .as_str()
                    .and_then(|r| r.strip_prefix("#/components/parameters/"))
                    .map_or(p, |name| &shared[name]);
                p["name"] == "dryRun" && p["in"] == "query"
            }))
    }

    /// The server's OpenAPI description, or `Null` when it serves none.
    pub(crate) async fn openapi(&self, call: CallOptions) -> Result<serde_json::Value> {
        let mut r = self.op_req(&routes::OPENAPI, &[])?;
        r.call = CallOptions {
            replay_limit: None,
            ..call
        };
        let resp = match self.send(r).await {
            Err(e) if matches!(e.status(), Some(404 | 405)) => {
                return Ok(serde_json::Value::Null);
            }
            other => other?,
        };
        let bytes = read_limited(resp, 16 << 20).await?;
        let doc: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| Error::parse("OpenAPI", e))?;
        if !doc["paths"].is_object() {
            return Err(Error::parse("OpenAPI", "expected paths"));
        }
        Ok(doc)
    }

    async fn send_inner(
        &self,
        r: &mut Req,
        deadline: Option<Duration>,
        end: Option<Instant>,
    ) -> Result<reqwest::Response> {
        if self.inner.read_only && !r.safe {
            return Err(Error::config(
                "a prebuilt HTTP client may follow write redirects. Use http_client_builder for writes",
            ));
        }
        // Stage once under the same deadline and cancellation as the send.
        // A single one-shot part makes the whole multipart request one-shot.
        let mut budget = r.call.replay_limit;
        match &mut r.body {
            ReqBody::Data { source, .. } => r.call.no_retry |= !source.prepare(&mut budget).await?,
            ReqBody::Multipart(parts) => {
                for part in parts {
                    r.call.no_retry |= !part.source.prepare(&mut budget).await?;
                }
            }
            _ => {}
        }
        let policy = &self.inner.retry;
        let max = if r.call.no_retry {
            0
        } else {
            policy.max_retries
        };
        let limits = self
            .inner
            .rate_limits
            .as_ref()
            .map(|limits| (limits, Route::new(&r.method, &r.url)));
        let mut attempt = 0u32;
        // The refusals and waits charged to the rate limit policy.
        let mut limited = 0u32;
        let mut waited = Duration::ZERO;
        let mut refreshed = false;
        let mut auth = self.auth_header(false).await?;
        loop {
            if let Some((limits, route)) = &limits {
                while let Err((policy, wait)) = limits.admit(route, Instant::now()) {
                    let late = end
                        .is_some_and(|end| wait >= end.saturating_duration_since(Instant::now()));
                    let total = waited.saturating_add(wait);
                    if late || total > limits.policy.max_wait {
                        return Err(Error::RateLimited {
                            policy,
                            retry_after: wait,
                        });
                    }
                    waited = total;
                    tokio::time::sleep(wait).await;
                }
            }
            let req = self.build(r, auth.as_deref(), end).await?;
            if r.call
                .cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(Error::Cancelled);
            }
            if let (Some(d), Some(end)) = (deadline, end)
                && Instant::now() >= end
            {
                return Err(Error::Deadline(d));
            }
            let wait = match self.inner.http.execute(req).await {
                Ok(resp) => {
                    let status = resp.status();
                    let refused = status == StatusCode::TOO_MANY_REQUESTS;
                    if let Some((limits, route)) = &limits {
                        limits.observe(route, refused, resp.headers(), Instant::now());
                    }
                    if status.is_success() || status == StatusCode::NOT_MODIFIED {
                        return Ok(resp);
                    }
                    if r.safe
                        && !r.call.no_retry
                        && status == StatusCode::UNAUTHORIZED
                        && !refreshed
                        && matches!(self.inner.auth, Auth::Source(_))
                    {
                        refreshed = true;
                        auth = self.auth_header(true).await?;
                        continue;
                    }
                    let delay = retry::server_delay(resp.headers());
                    let limits = limits.as_ref().filter(|_| refused).map(|(l, _)| &l.policy);
                    let (wait, retry) = if let Some(limits) = limits {
                        let wait = delay.unwrap_or_else(|| policy.backoff(limited));
                        let total = waited.saturating_add(wait);
                        let retry = !r.call.no_retry
                            && limited < limits.max_retries
                            && total <= limits.max_wait;
                        limited += 1;
                        waited = total;
                        (wait, retry)
                    } else {
                        let wait = delay.unwrap_or_else(|| policy.backoff(attempt));
                        let retry = attempt < max
                            && retry::retryable_status(status, resp.headers(), r.safe)
                            && delay.is_none_or(|d| d <= policy.max_retry_after);
                        attempt += 1;
                        (wait, retry)
                    };
                    // Only a read can skip a proxy's non-JSON diagnostic. A write
                    // needs an explicit, verifiable refusal before any replay.
                    if !retry || !r.safe || json_diagnostic(resp.headers()) {
                        let failure = status_error(r, resp, deadline, limits.is_some()).await?;
                        if !retry || !failure.retryable {
                            return Err(Error::Status(failure));
                        }
                    }
                    wait
                }
                Err(e) => {
                    if e.is_timeout() {
                        return Err(Error::Deadline(deadline.unwrap_or_default()));
                    }
                    // a connection that was never made carried no request; other
                    // failures may have reached the server
                    let retry = e.is_connect() || r.safe;
                    if attempt >= max || !retry {
                        return Err(Error::Transport {
                            url: r.url.to_string(),
                            source: e,
                        });
                    }
                    let wait = policy.backoff(attempt);
                    attempt += 1;
                    wait
                }
            };
            if let (Some(d), Some(end)) = (deadline, end)
                && wait >= end.saturating_duration_since(Instant::now())
            {
                return Err(Error::Deadline(d));
            }
            let wake = Instant::now()
                .checked_add(wait)
                .ok_or_else(|| Error::config("retry delay is too large"))?;
            tokio::time::sleep_until(wake.into()).await;
        }
    }

    /// Any other JSON operation of the server's API: the method, the path under the base
    /// URL with its parameters already filled in and percent-encoded (such as
    /// `/api/v1/datasets/lib/settings/compaction`), the query parameters and an optional JSON body. It returns
    /// the JSON body, `Null` when the body is empty. Requests sent this way go through the
    /// same authentication, retries and errors, but the contract test does not cover
    /// them. GET, HEAD and OPTIONS are treated as reads.
    pub async fn call_json(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let base = self.inner.base.as_ref().ok_or_else(|| {
            Error::config("this client has no server URL (use Client::builder(url))")
        })?;
        let url = base
            .join(path.trim_start_matches('/'))
            .map_err(|e| Error::config(format!("{path}: {e}")))?;
        let mut r = Req::new(method, url);
        for (k, v) in query {
            r.query.push((k.to_string(), v.to_string()));
        }
        if let Some(b) = body {
            r.body = ReqBody::json(b);
        }
        r.accept = Some("application/json");
        let resp = self.send(r).await?;
        read_json(resp).await
    }
}

/// The JSON body of a response, `Null` when empty.
pub(crate) async fn read_json(resp: Resp) -> Result<serde_json::Value> {
    read_typed(resp).await
}

/// Decode directly from the wire. An empty success has JSON null semantics, so a
/// required response model still fails and an optional one can represent absence.
pub(crate) async fn read_typed<T: serde::de::DeserializeOwned>(resp: Resp) -> Result<T> {
    let request_id = resp.response.headers().get("x-request-id").cloned();
    let bytes = read_bytes(resp).await?;
    let json: &[u8] = if bytes.iter().all(u8::is_ascii_whitespace) {
        b"null"
    } else {
        &bytes
    };
    serde_json::from_slice(json).map_err(|e| Error::Parse {
        format: "JSON".into(),
        message: e.to_string(),
        request_id: request_id.and_then(|v| v.to_str().ok().map(str::to_owned)),
    })
}

/// The whole body, under the call's cancellation token.
pub(crate) async fn read_bytes(resp: Resp) -> Result<Bytes> {
    read_limited(resp, usize::MAX).await
}

pub(crate) async fn read_limited(resp: Resp, limit: usize) -> Result<Bytes> {
    let url = resp.response.url().to_string();
    let deadline = resp.deadline;
    let fut = async move {
        if limit == usize::MAX && resp.idle.is_none() {
            return Ok::<_, Error>(resp.response.bytes().await);
        }
        let mut response = resp.response;
        let mut bytes = bytes::BytesMut::new();
        loop {
            let chunk = match resp.idle {
                Some(idle) => tokio::time::timeout(idle, response.chunk())
                    .await
                    .map_err(|_| Error::TransferIdle(idle))?,
                None => response.chunk().await,
            };
            match chunk {
                Ok(Some(chunk)) => {
                    if chunk.len() > limit - bytes.len() {
                        return Err(Error::parse("JSON", format!("reply exceeds {limit} bytes")));
                    }
                    bytes.extend_from_slice(&chunk)
                }
                Ok(None) => return Ok(Ok(bytes.freeze())),
                Err(e) => return Ok(Err(e)),
            }
        }
    };
    let res = match &resp.cancel {
        Some(c) => tokio::select! {
            biased;
            _ = c.cancelled() => return Err(Error::Cancelled),
            r = fut => r,
        },
        None => fut.await,
    };
    res?.map_err(|e| {
        if e.is_timeout() {
            Error::Deadline(deadline.unwrap_or_default())
        } else {
            Error::Transport { url, source: e }
        }
    })
}

fn json_diagnostic(headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(reqwest::header::CONTENT_TYPE).iter();
    let Some(value) = types.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let media = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    types.next().is_none()
        && (media == "application/json"
            || media
                .strip_prefix("application/")
                .and_then(|subtype| subtype.strip_suffix("+json"))
                .is_some_and(|name| {
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
                }))
}

/// Decode the replay decision from the original bytes. A JSON map would silently
/// keep the last of two conflicting outcomes or retry flags.
fn write_refused(bytes: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Refusal<'a> {
        write_outcome: &'a str,
        retryable: bool,
        code: Option<&'a str>,
    }
    serde_json::from_slice::<Refusal>(bytes).is_ok_and(|refusal| {
        refusal.retryable
            && refusal.write_outcome == "not-committed"
            && !matches!(
                refusal.code,
                Some("cancelled" | "timeout" | "query-timeout")
            )
    })
}

/// Whether a `429` is exactly the refusal of Sparkles' limiter, which answers before it
/// starts a request. The body names no write outcome, so any other or missing member, or a
/// `Retry-After` that disagrees with it, leaves the outcome unproven. `classes` are the ones
/// the server may charge the operation to. Without any, no reply counts as a refusal, which
/// covers other statuses, clients without a rate limit policy and requests that are not
/// writes of a Sparkles operation.
fn limiter_refused(classes: &[&str], headers: &HeaderMap, bytes: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Limited<'a> {
        error: String,
        limit_class: &'a str,
        reason: &'a str,
        retry_after_seconds: u64,
        /// Added to every error body for a caller who can see it.
        #[serde(rename = "requestId")]
        _request_id: Option<serde::de::IgnoredAny>,
    }
    if classes.is_empty() {
        return false;
    }
    let mut delays = headers.get_all(reqwest::header::RETRY_AFTER).iter();
    let (Some(delay), None) = (delays.next(), delays.next()) else {
        return false;
    };
    serde_json::from_slice::<Limited>(bytes).is_ok_and(|limited| {
        !limited.error.is_empty()
            && match limited.reason {
                "rate" => classes.contains(&limited.limit_class),
                "failures" => limited.limit_class == "preauth",
                _ => false,
            }
            // the limiter rounds its delays up to a second
            && limited.retry_after_seconds >= 1
            && delay.as_bytes() == limited.retry_after_seconds.to_string().as_bytes()
    })
}

/// The outcome in the headers of a refused preview: the request asked for a dry run, and
/// the response is marked as one and names a single outcome.
fn preview_outcome(r: &Req, headers: &HeaderMap) -> Option<String> {
    let single = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value)
    };
    (r.is_dry_run() && single("sparkles-dry-run")?.eq_ignore_ascii_case("true"))
        .then(|| single("sparkles-dry-run-outcome").map(str::to_owned))
        .flatten()
}

/// The error of a non-2xx response, with the server's JSON error body when it has one.
/// The body of a refused preview is a report, which holds the validation results, so it
/// is read up to the limit of a write response instead of that of a diagnostic.
async fn status_error(
    r: &Req,
    mut resp: reqwest::Response,
    deadline: Option<Duration>,
    limiter: bool,
) -> Result<Box<StatusError>> {
    const MAX_DIAGNOSTIC: usize = 64 * 1024;
    const MAX_PREVIEW: usize = 16 << 20;
    let status = resp.status();
    let classes = match r.op {
        Some(op) if limiter && status == StatusCode::TOO_MANY_REQUESTS => op.write_limit_classes(),
        _ => &[],
    };
    let url = resp.url().to_string();
    let headers = resp.headers().clone();
    let preview_outcome = preview_outcome(r, &headers);
    let limit = if preview_outcome.is_some() {
        MAX_PREVIEW
    } else {
        MAX_DIAGNOSTIC
    };
    let mut bytes = Vec::new();
    let truncated = loop {
        let chunk = match r.call.idle {
            Some(idle) => tokio::time::timeout(idle, resp.chunk())
                .await
                .map_err(|_| Error::TransferIdle(idle))?,
            None => resp.chunk().await,
        };
        match chunk {
            Ok(Some(chunk)) => {
                let remaining = limit - bytes.len();
                bytes.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
                if chunk.len() > remaining {
                    break true;
                }
            }
            Ok(None) => break false,
            Err(e) if e.is_timeout() => return Err(Error::Deadline(deadline.unwrap_or_default())),
            Err(_) => break true,
        }
    };
    let body: serde_json::Value = if truncated {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_default()
    };
    let mut error = diagnostic(status, r.method.to_string(), url, body, || {
        let t: String = String::from_utf8_lossy(&bytes)
            .trim()
            .chars()
            .take(500)
            .collect();
        if t.is_empty() {
            status.canonical_reason().unwrap_or("error").to_string()
        } else {
            t
        }
    });
    if !r.safe && matches!(error.status, 301 | 302 | 303 | 307 | 308) {
        error.message = "refusing to redirect a write".into();
    }
    error.truncated = truncated;
    error.preview_outcome = preview_outcome;
    error.retry_after = retry::retry_after(&headers);
    error.request_id = error.request_id.or_else(|| {
        headers
            .get("x-request-id")?
            .to_str()
            .ok()
            .map(str::to_owned)
    });
    error.retryable = retry::retryable_status(status, &headers, r.safe)
        && !matches!(error.cause, StatusCause::Cancelled | StatusCause::Timeout)
        && error.body["retryable"] != false
        && !matches!(error.write_outcome.as_deref(), Some("committed" | "unknown"))
        // Serde also accepts a positional array for a struct. Replay requires
        // named fields on a complete object, with duplicate keys rejected.
        && (r.safe
            || (!truncated
                && error.body.is_object()
                && json_diagnostic(&headers)
                && (write_refused(&bytes) || limiter_refused(classes, &headers, &bytes))));
    Ok(error)
}

/// HTTP failures and background tasks carry the same JSON diagnostics. Only
/// the original HTTP response can supply evidence for replaying a request.
pub(crate) fn diagnostic(
    status: StatusCode,
    method: String,
    url: String,
    body: serde_json::Value,
    fallback: impl FnOnce() -> String,
) -> Box<StatusError> {
    let s = |k: &str| body.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let n = |k: &str| {
        body.get(k)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    };
    let code = s("code");
    let cause = match code.as_deref() {
        Some("cancelled") => StatusCause::Cancelled,
        Some("timeout" | "query-timeout") => StatusCause::Timeout,
        Some("writer-busy" | "busy") => StatusCause::Busy,
        _ if status == StatusCode::REQUEST_TIMEOUT => StatusCause::Timeout,
        _ => match (s("budget"), n("limit"), n("requested")) {
            (Some(kind), Some(limit), Some(requested)) => StatusCause::Budget {
                kind,
                limit,
                requested,
            },
            _ => StatusCause::Other,
        },
    };
    let write_outcome = s("writeOutcome");
    let message = s("error")
        .or_else(|| s("error_description"))
        .unwrap_or_else(fallback);

    Box::new(StatusError {
        status: status.as_u16(),
        cause,
        retryable: false,
        write_outcome,
        truncated: false,
        method,
        url,
        message,
        code,
        detail: s("detail"),
        line: n("line"),
        column: n("column"),
        request_id: s("requestId"),
        retry_after: None,
        body,
        preview_outcome: None,
    })
}

#[cfg(test)]
#[tokio::test]
async fn a_refused_preview_keeps_a_report_larger_than_a_diagnostic() {
    let report = serde_json::json!({
        "dryRun": true,
        "outcome": "rejected",
        "error": "the write does not conform",
        "validation": { "results": ["x".repeat(100 << 10)] },
    });
    let failure = async |asked: bool, marked: &str, outcomes: &[&str]| {
        let mut response = axum::http::Response::builder()
            .status(422)
            .header("content-type", "application/json")
            .header("sparkles-dry-run", marked);
        for outcome in outcomes {
            response = response.header("sparkles-dry-run-outcome", *outcome);
        }
        let mut req = Req::new(
            Method::POST,
            Url::parse("https://example.org/api/v1/datasets/ds/upload").unwrap(),
        );
        if asked {
            req.param("dryRun", "true");
        }
        let response = response.body(report.to_string()).unwrap();
        status_error(&req, response.into(), None, false)
            .await
            .unwrap()
    };
    let kept = failure(true, "true", &["rejected"]).await;
    assert!(!kept.truncated);
    assert_eq!(kept.body, report);
    assert_eq!(kept.preview_outcome.as_deref(), Some("rejected"));
    // any other response keeps the limit of a diagnostic
    for (asked, marked, outcomes) in [
        (false, "true", &["rejected"][..]),
        (true, "false", &["rejected"]),
        (true, "true", &[]),
        (true, "true", &["rejected", "commit"]),
    ] {
        let other = failure(asked, marked, outcomes).await;
        assert!(other.truncated, "{asked} {marked} {outcomes:?}");
        assert!(other.body.is_null() && other.preview_outcome.is_none());
    }
}

#[tokio::test]
async fn an_interrupted_refusal_cannot_authorize_a_write() {
    let bytes = Bytes::from_static(br#"{"writeOutcome":"not-committed","retryable":true}"#);
    let body = reqwest::Body::wrap_stream(futures_util::stream::iter([
        Ok(bytes),
        Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
    ]));
    let response = axum::http::Response::builder()
        .status(503)
        .header("retry-after", "0")
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let req = Req::new(
        Method::POST,
        Url::parse("https://example.org/update").unwrap(),
    );
    let failure = status_error(&req, response.into(), None, false)
        .await
        .unwrap();
    assert!(failure.truncated);
    assert!(!failure.retryable);
    assert!(failure.write_outcome.is_none());
}

#[test]
fn only_the_limiter_reply_shows_a_write_was_not_started() {
    let one = HeaderMap::from_iter([(reqwest::header::RETRY_AFTER, HeaderValue::from_static("1"))]);
    let body = |class: &str, reason: &str, rest: &str| {
        format!(
            r#"{{"error":"slow","limitClass":"{class}","reason":"{reason}","retryAfterSeconds":1{rest}}}"#
        )
    };
    let exact = body("update", "rate", "");
    for body in [
        exact.clone(),
        body("preauth", "failures", ""),
        body("update", "rate", r#","requestId":"r1""#),
    ] {
        assert!(
            limiter_refused(&["update"], &one, body.as_bytes()),
            "{body}"
        );
    }
    for body in [
        body("proxy", "rate", ""),
        body("preauth", "rate", ""),
        body("query", "rate", ""),
        body("admin", "rate", ""),
        body("update", "failures", ""),
        body("update", "mint", ""),
        body("update", "rate", r#","writeOutcome":null"#),
        body("update", "rate", r#","writeOutcome":"unknown""#),
        body("update", "rate", r#","retryable":false"#),
        body("update", "rate", r#","limitClass":"update""#),
        exact.replace(r#""error":"slow","#, ""),
        exact.replace(r#""slow""#, r#""""#),
        exact.replace(r#","retryAfterSeconds":1"#, ""),
        exact.replace(":1}", ":2}"),
        r#"{"error":"slow down"}"#.to_owned(),
        String::new(),
    ] {
        assert!(
            !limiter_refused(&["update"], &one, body.as_bytes()),
            "{body}"
        );
    }
    assert!(!limiter_refused(
        &["update"],
        &HeaderMap::new(),
        exact.as_bytes()
    ));
    assert!(!limiter_refused(&["admin"], &one, exact.as_bytes()));
    for body in [exact.clone(), body("preauth", "failures", "")] {
        assert!(!limiter_refused(&[], &one, body.as_bytes()), "{body}");
    }
    assert!(limiter_refused(
        &["query", "update"],
        &one,
        exact.as_bytes()
    ));
    let zero =
        HeaderMap::from_iter([(reqwest::header::RETRY_AFTER, HeaderValue::from_static("0"))]);
    assert!(!limiter_refused(
        &["update"],
        &zero,
        exact.replace(":1}", ":0}").as_bytes()
    ));
    let mut two = one;
    two.append(reqwest::header::RETRY_AFTER, HeaderValue::from_static("1"));
    assert!(!limiter_refused(&["update"], &two, exact.as_bytes()));
}

/// Base64 for the Basic header, without a dependency.
mod base64_lite {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(input: &[u8]) -> String {
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[cfg(test)]
    #[test]
    fn rfc4648_vectors() {
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(i.as_bytes()), o);
        }
    }
}

/// `application/x-www-form-urlencoded` without a dependency.
mod url {
    pub fn form_urlencoded_serialize(pairs: &[(String, String)]) -> String {
        let mut s = reqwest::Url::parse("x:/").expect("a valid URL");
        s.query_pairs_mut().extend_pairs(pairs);
        s.query().unwrap_or_default().to_string()
    }
}
