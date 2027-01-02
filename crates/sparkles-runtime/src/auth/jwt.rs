//! JWTs signed by an identity provider: a cached JSON Web Key Set that follows key
//! rotation, and the validation shared by ID tokens, API access tokens, back-channel
//! logout tokens and Cloudflare Access assertions (RFC 7519 §7.2, RFC 7515 §4.1.11).
//!
//! Only the asymmetric algorithms of the caller's allow-list are accepted; `none` and
//! HMAC never are, and a header naming critical extensions or an encryption is refused.
//! The key is taken from the provider's key set by `kid` (never from the token's own
//! `jwk`, `jku`, `x5u` or `x5c`), and a key whose `use` or `alg` says otherwise is not
//! used.

use anyhow::{Context, Result, bail};
use jsonwebtoken::jwk::{Jwk, JwkSet, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use parking_lot::Mutex;
use serde_json::{Map, Value as J};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Clock skew tolerated on `exp`, `nbf` and `iat`.
pub const LEEWAY_SECS: u64 = 60;
/// The key set is fetched again after this long, or after half of its largest stale age
/// when that is shorter.
pub const JWKS_REFRESH: Duration = Duration::from_secs(3600);
/// A token signed with a key the cached set does not hold fetches the set again, at
/// most this often (keys rotate; random key ids must not make the server hammer the
/// provider).
pub const JWKS_MIN_REFRESH: Duration = Duration::from_secs(300);
/// After a failed fetch the provider is left alone for this long, twice as long after each
/// further one, up to [`JWKS_MAX_BACKOFF`].
pub const JWKS_BACKOFF: Duration = Duration::from_secs(1);
pub const JWKS_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Longest token accepted (a few KiB in practice).
pub const MAX_TOKEN_LEN: usize = 16 << 10;

/// Why a JWT was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JwtError {
    /// not a JWS compact serialization, or an unreadable header
    Malformed,
    /// a bad signature, an unknown key, a wrong issuer or audience, a missing claim …
    Invalid(String),
    Expired,
    /// the key set (or the provider's discovery document) could not be fetched
    Unavailable(String),
}

impl std::fmt::Display for JwtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JwtError::Malformed => write!(f, "malformed token"),
            JwtError::Invalid(why) => write!(f, "invalid token: {why}"),
            JwtError::Expired => write!(f, "token expired"),
            JwtError::Unavailable(why) => write!(f, "keys unavailable: {why}"),
        }
    }
}

/// Whether `s` has the shape of a JWS in compact serialization: three base64url
/// segments (the signature may not be empty).
pub fn looks_like_jwt(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    s.len() <= MAX_TOKEN_LEN
        && parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// What a fetch of the key set ended with. The error is a text, since every request that
/// waited for the fetch gets a copy.
type Fetched = Result<Arc<JwkSet>, Arc<str>>;

/// A provider's key set, fetched on first use and again after [`JWKS_REFRESH`].
///
/// * At most one fetch runs at a time, in a task of its own. Requests that need its result
///   wait for it together, and one that goes away does not stop it.
/// * A failed fetch starts a backoff ([`JWKS_BACKOFF`]) during which no request starts
///   another.
/// * While fetches fail, the keys of the last successful one verify until they are
///   `max_stale` old. After that every token is refused ([`JwtError::Unavailable`]), since
///   the provider may have withdrawn a key in the meantime.
/// * An unknown key id fetches the set early, at most once per [`JWKS_MIN_REFRESH`].
pub struct Jwks(Arc<Inner>);

struct Inner {
    http: reqwest::Client,
    max_stale: Duration,
    state: Mutex<KeyState>,
    fetched: AtomicU64,
    failed: AtomicU64,
    /// added to the clock, so that tests need not wait
    #[cfg(test)]
    skew: Mutex<Duration>,
}

#[derive(Default)]
struct KeyState {
    /// the last set fetched, and when
    keys: Option<(Arc<JwkSet>, Instant)>,
    /// fetches that failed since the last success
    failures: u32,
    /// when the backoff of the last failure ends
    retry_at: Option<Instant>,
    /// when an unknown key id last caused a fetch that succeeded
    forced: Option<Instant>,
    /// the fetch in progress
    fetch: Option<watch::Receiver<Option<Fetched>>>,
}

impl KeyState {
    fn waits(&self, now: Instant) -> Option<Duration> {
        self.retry_at
            .and_then(|t| t.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }
}

fn backoff(failures: u32) -> Duration {
    JWKS_BACKOFF
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(JWKS_MAX_BACKOFF)
}

/// Wait for a fetch that [`Inner::fetch`] returned.
async fn finished(mut fetch: watch::Receiver<Option<Fetched>>) -> Fetched {
    match fetch.wait_for(Option::is_some).await {
        Ok(r) => r.clone().expect("waited for a result"),
        Err(_) => Err("the fetch of the key set was abandoned".into()),
    }
}

impl Inner {
    fn now(&self) -> Instant {
        #[cfg(test)]
        {
            Instant::now() + *self.skew.lock()
        }
        #[cfg(not(test))]
        {
            Instant::now()
        }
    }

    /// Join the fetch in progress, or start one.
    fn fetch(
        self: &Arc<Self>,
        st: &mut KeyState,
        url: &str,
        unknown_kid: bool,
    ) -> watch::Receiver<Option<Fetched>> {
        // a sender that is gone without a result belonged to a runtime that stopped
        if let Some(f) = &st.fetch
            && f.has_changed().is_ok()
        {
            return f.clone();
        }
        let (tx, rx) = watch::channel(None);
        st.fetch = Some(rx.clone());
        let (this, url) = (self.clone(), url.to_string());
        tokio::spawn(async move {
            let r = get_json::<JwkSet>(&this.http, &url).await;
            let r = this.finish(&url, r, unknown_kid);
            // the requests that waited may all be gone
            let _ = tx.send(Some(r));
        });
        rx
    }

    fn finish(&self, url: &str, r: Result<JwkSet>, unknown_kid: bool) -> Fetched {
        let now = self.now();
        let mut st = self.state.lock();
        st.fetch = None;
        match r {
            Ok(set) => {
                self.fetched.fetch_add(1, Ordering::Relaxed);
                if std::mem::take(&mut st.failures) > 0 {
                    tracing::info!(target: "sparkles::auth::jwt", "the key set {url} is available again");
                }
                st.retry_at = None;
                if unknown_kid {
                    st.forced = Some(now);
                }
                let set = Arc::new(set);
                st.keys = Some((set.clone(), now));
                Ok(set)
            }
            Err(e) => {
                self.failed.fetch_add(1, Ordering::Relaxed);
                st.failures = st.failures.saturating_add(1);
                let wait = backoff(st.failures);
                st.retry_at = Some(now + wait);
                let keys = match &st.keys {
                    Some((_, at)) => {
                        let age = now.saturating_duration_since(*at);
                        match self.max_stale.checked_sub(age).filter(|d| !d.is_zero()) {
                            Some(left) => format!("the cached keys verify for {left:.0?} more"),
                            None => "the cached keys are too old to verify tokens".into(),
                        }
                    }
                    None => "no keys are cached".into(),
                };
                tracing::warn!(target: "sparkles::auth::jwt", "cannot fetch the key set {url}: {e:#}; {keys}, next attempt in {wait:?} at the earliest");
                Err(format!("{e:#}").into())
            }
        }
    }
}

impl Jwks {
    /// `max_stale`: how old the keys may get while the provider cannot be reached.
    pub fn new(http: reqwest::Client, max_stale: Duration) -> Jwks {
        Jwks(Arc::new(Inner {
            http,
            max_stale,
            state: Mutex::default(),
            fetched: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            #[cfg(test)]
            skew: Mutex::default(),
        }))
    }

    /// The cached set, unless it is older than `max_stale`.
    fn usable(&self, st: &KeyState) -> Option<(Arc<JwkSet>, Duration)> {
        let (set, at) = st.keys.as_ref()?;
        let age = self.0.now().saturating_duration_since(*at);
        (age < self.0.max_stale).then(|| (set.clone(), age))
    }

    fn backing_off(wait: Duration) -> Arc<str> {
        format!(
            "the last fetch of the key set failed; the next attempt is in {} s",
            wait.as_secs() + 1
        )
        .into()
    }

    /// The key set at `url`: the cached one, or a fresh one when it is due.
    async fn get(&self, url: &str) -> Fetched {
        let fetch = {
            let mut st = self.0.state.lock();
            let waits = st.waits(self.0.now());
            match self.usable(&st) {
                Some((set, age)) => {
                    let due = age >= JWKS_REFRESH.min(self.0.max_stale / 2);
                    if !due && st.failures == 0 {
                        return Ok(set);
                    }
                    // in an outage no request waits for the provider while keys are left
                    if st.failures > 0 {
                        if waits.is_none() {
                            self.0.fetch(&mut st, url, false);
                        }
                        return Ok(set);
                    }
                }
                None => {
                    if let Some(wait) = waits {
                        return Err(Self::backing_off(wait));
                    }
                }
            }
            self.0.fetch(&mut st, url, false)
        };
        match finished(fetch).await {
            Ok(set) => Ok(set),
            // the keys may have become too old in the meantime
            Err(e) => match self.usable(&self.0.state.lock()) {
                Some((set, _)) => Ok(set),
                None => Err(e),
            },
        }
    }

    /// A set newer than `seen`, which lacks a token's key id: the provider may have rotated
    /// its keys. `None`: it was asked for that reason within [`JWKS_MIN_REFRESH`].
    async fn newer(&self, url: &str, seen: &Arc<JwkSet>) -> Result<Option<Arc<JwkSet>>, Arc<str>> {
        let fetch = {
            let mut st = self.0.state.lock();
            let now = self.0.now();
            if let Some((set, _)) = self.usable(&st)
                && !Arc::ptr_eq(&set, seen)
            {
                // another request fetched it since
                return Ok(Some(set));
            }
            if st.fetch.is_none() {
                if let Some(wait) = st.waits(now) {
                    return Err(Self::backing_off(wait));
                }
                if st
                    .forced
                    .is_some_and(|t| now.saturating_duration_since(t) < JWKS_MIN_REFRESH)
                {
                    return Ok(None);
                }
            }
            self.0.fetch(&mut st, url, true)
        };
        finished(fetch).await.map(Some)
    }

    pub fn stats(&self) -> JwksStats {
        let st = self.0.state.lock();
        let now = self.0.now();
        JwksStats {
            age: st
                .keys
                .as_ref()
                .map(|(_, at)| now.saturating_duration_since(*at)),
            max_stale: self.0.max_stale,
            failing: st.failures > 0,
            fetched: self.0.fetched.load(Ordering::Relaxed),
            failed: self.0.failed.load(Ordering::Relaxed),
        }
    }
}

/// The state of a key cache for the metrics.
#[derive(Clone, Debug)]
pub struct JwksStats {
    /// since the last successful fetch; `None` before the first
    pub age: Option<Duration>,
    pub max_stale: Duration,
    /// the last fetch failed
    pub failing: bool,
    pub fetched: u64,
    pub failed: u64,
}

/// The `sparkles_auth_jwks_*` metric families, one series per provider.
pub fn render_jwks_metrics(o: &mut String, providers: &[(&str, JwksStats)]) {
    use std::fmt::Write;
    if providers.is_empty() {
        return;
    }
    let mut family =
        |name: &str, kind: &str, help: &str, value: &dyn Fn(&JwksStats) -> Vec<(&str, String)>| {
            let _ = writeln!(o, "# HELP {name} {help}");
            let _ = writeln!(o, "# TYPE {name} {kind}");
            for (provider, s) in providers {
                for (labels, v) in value(s) {
                    let _ = writeln!(o, "{name}{{provider=\"{provider}\"{labels}}} {v}");
                }
            }
        };
    family(
        "sparkles_auth_jwks_age_seconds",
        "gauge",
        "Seconds since the identity provider's keys were last fetched.",
        &|s| {
            s.age
                .iter()
                .map(|a| ("", a.as_secs().to_string()))
                .collect()
        },
    );
    family(
        "sparkles_auth_jwks_max_stale_seconds",
        "gauge",
        "The age from which the keys no longer verify tokens.",
        &|s| vec![("", s.max_stale.as_secs().to_string())],
    );
    family(
        "sparkles_auth_jwks_failing",
        "gauge",
        "1 while the last fetch of the identity provider's keys failed.",
        &|s| vec![("", u8::from(s.failing).to_string())],
    );
    family(
        "sparkles_auth_jwks_fetches_total",
        "counter",
        "Fetches of the identity provider's keys by result.",
        &|s| {
            vec![
                (",result=\"ok\"", s.fetched.to_string()),
                (",result=\"error\"", s.failed.to_string()),
            ]
        },
    );
}

/// The largest response body read from an identity provider. Discovery documents, key
/// sets, token responses and UserInfo answers are a few KiB.
pub const MAX_IDP_BODY: usize = 1 << 20;

/// The HTTP client for an identity provider at `base` (an issuer or team domain).
///
/// It has a 10 s timeout and follows no redirects. It uses the proxy named by the
/// environment (`HTTPS_PROXY`, `NO_PROXY`), because a provider outside the network is
/// often reachable only through one. HTTPS goes through such a proxy as a tunnel, so the
/// proxy sees the host name and not the token exchange. A loopback provider over plain
/// HTTP never uses a proxy, since the proxy would then see the codes and tokens.
pub fn idp_client(base: &str) -> Result<reqwest::Client> {
    let b = reqwest::Client::builder()
        .tls_certs_merge(sparkles::outbound::fallback_roots()?)
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none());
    let loopback = reqwest::Url::parse(base).is_ok_and(|u| {
        matches!(
            u.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        )
    });
    Ok(if loopback { b.no_proxy() } else { b }.build()?)
}

/// Read a provider's response body, refusing one larger than [`MAX_IDP_BODY`].
pub async fn read_capped(mut r: reqwest::Response, what: &str) -> Result<Vec<u8>> {
    let too_large = || anyhow::anyhow!("{what}: the response is larger than {MAX_IDP_BODY} bytes");
    if r.content_length().is_some_and(|n| n > MAX_IDP_BODY as u64) {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = r.chunk().await.with_context(|| what.to_string())? {
        if body.len() + chunk.len() > MAX_IDP_BODY {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Refuse a request to the identity provider while the server is offline.
pub fn online() -> Result<()> {
    sparkles::outbound::check_process_online().map_err(|e| anyhow::anyhow!("{e}"))
}

/// GET a JSON document (no redirects are followed: the client is built without them).
pub async fn get_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<T> {
    online()?;
    let r = http
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    let status = r.status();
    let body = read_capped(r, &format!("GET {url}")).await?;
    if !status.is_success() {
        bail!("GET {url}: {status}");
    }
    serde_json::from_slice(&body).with_context(|| format!("GET {url}: invalid JSON"))
}

/// What a token must satisfy beyond its signature.
pub struct Expect<'a> {
    pub issuer: &'a str,
    /// one of them must be in `aud`
    pub audiences: &'a [String],
    pub algorithms: &'a [Algorithm],
    /// registered claims that must be present besides `iss` and `aud` (`exp`, `sub`,
    /// `nbf`)
    pub required: &'a [&'a str],
}

/// The key of `set` for a token with this header: by key id, or the only signing key
/// when the token names none; a key whose `use` or `alg` contradicts the header is not
/// a match.
fn pick<'a>(set: &'a JwkSet, kid: Option<&str>, alg: Algorithm) -> Option<&'a Jwk> {
    // a key without `alg` may serve any algorithm of its type (the decoder refuses one
    // of another family)
    let usable = |k: &&Jwk| {
        !matches!(&k.common.public_key_use, Some(u) if *u != PublicKeyUse::Signature)
            && k.common
                .key_algorithm
                .is_none_or(|a| a.to_string() == format!("{alg:?}"))
    };
    match kid {
        Some(kid) => set
            .keys
            .iter()
            .filter(usable)
            .find(|k| k.common.key_id.as_deref() == Some(kid)),
        None => {
            let mut keys = set.keys.iter().filter(usable);
            let first = keys.next()?;
            keys.next().is_none().then_some(first)
        }
    }
}

/// Check a JWT's signature against the key set at `jwks_url` and its claims against
/// `e`; returns the claims.
pub async fn verify(
    token: &str,
    jwks: &Jwks,
    jwks_url: &str,
    e: &Expect<'_>,
) -> Result<Map<String, J>, JwtError> {
    if !looks_like_jwt(token) {
        return Err(JwtError::Malformed);
    }
    // `alg: none` and unknown algorithms fail to parse here
    let header = jsonwebtoken::decode_header(token).map_err(|_| JwtError::Malformed)?;
    if !e.algorithms.contains(&header.alg) {
        return Err(JwtError::Invalid(format!(
            "algorithm {:?} is not accepted",
            header.alg
        )));
    }
    if header.crit.as_ref().is_some_and(|c| !c.is_empty()) {
        return Err(JwtError::Invalid(
            "the header names critical extensions".into(),
        ));
    }
    if header.enc.is_some() {
        return Err(JwtError::Invalid("an encrypted token".into()));
    }
    let kid = header.kid.as_deref();
    let unavailable = |e: Arc<str>| JwtError::Unavailable(e.to_string());
    let set = jwks.get(jwks_url).await.map_err(unavailable)?;
    let jwk = match pick(&set, kid, header.alg) {
        Some(k) => k.clone(),
        None => {
            // the provider may have rotated its keys since the set was fetched
            let newer = jwks.newer(jwks_url, &set).await.map_err(unavailable)?;
            newer
                .as_ref()
                .and_then(|s| pick(s, kid, header.alg))
                .cloned()
                .ok_or_else(|| JwtError::Invalid("no key of the provider matches".into()))?
        }
    };
    let key =
        DecodingKey::from_jwk(&jwk).map_err(|e| JwtError::Invalid(format!("unusable key: {e}")))?;
    let mut v = Validation::new(header.alg);
    v.leeway = LEEWAY_SECS;
    v.validate_nbf = true;
    v.validate_exp = true;
    v.set_issuer(&[e.issuer]);
    v.set_audience(e.audiences);
    let mut required = vec!["iss", "aud"];
    required.extend_from_slice(e.required);
    v.set_required_spec_claims(&required);
    let data = jsonwebtoken::decode::<Map<String, J>>(token, &key, &v).map_err(|err| {
        use jsonwebtoken::errors::ErrorKind;
        match err.kind() {
            ErrorKind::ExpiredSignature => JwtError::Expired,
            k => JwtError::Invalid(format!("{k:?}")),
        }
    })?;
    let claims = data.claims;
    // an `iss` array satisfies jsonwebtoken when it contains the issuer: it must be the
    // issuer itself
    if claims.get("iss").and_then(J::as_str) != Some(e.issuer) {
        return Err(JwtError::Invalid("wrong issuer".into()));
    }
    if let Some(iat) = claims.get("iat") {
        let now = jsonwebtoken::get_current_timestamp() as f64;
        match iat.as_f64() {
            Some(t) if t <= now + LEEWAY_SECS as f64 => {}
            Some(_) => return Err(JwtError::Invalid("issued in the future".into())),
            None => return Err(JwtError::Invalid("iat is not a number".into())),
        }
    }
    Ok(claims)
}

/// A claim as one string or a list of strings (`aud`, `groups`).
pub fn strings(v: Option<&J>) -> Vec<String> {
    match v {
        Some(J::String(s)) => vec![s.clone()],
        Some(J::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// The scopes an access token grants: `scope` (space-separated, RFC 8693 §4.2 and RFC
/// 9068 §2.2.3) or `scp` (a list or a string, as some providers write it).
pub fn scopes(claims: &Map<String, J>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in ["scope", "scp"] {
        match claims.get(k) {
            Some(J::String(s)) => out.extend(s.split_whitespace().map(str::to_string)),
            Some(J::Array(a)) => {
                out.extend(a.iter().filter_map(|x| x.as_str().map(str::to_string)))
            }
            _ => {}
        }
    }
    out
}

/// An account name from a claim: 1–256 bytes without control characters.
pub fn name_claim(claims: &Map<String, J>, claim: &str) -> Option<String> {
    claims
        .get(claim)
        .and_then(J::as_str)
        .filter(|n| !n.is_empty() && n.len() <= 256 && !n.chars().any(char::is_control))
        .map(str::to_string)
}

// ------------------------------------------------------------------ Cloudflare ------

/// Cloudflare Access (`[cloudflare_access]`): the `Cf-Access-Jwt-Assertion` header the
/// Access edge adds to every request it lets through, verified against the team's keys.
pub struct CloudflareAccess {
    /// `https://<team>.cloudflareaccess.com`, the tokens' issuer
    pub team_domain: String,
    /// the application's AUD tags
    pub audiences: Vec<String>,
    pub groups_claim: Option<String>,
    keys: Jwks,
}

/// The header Cloudflare Access adds.
pub const CF_ASSERTION: &str = "cf-access-jwt-assertion";

impl CloudflareAccess {
    pub fn new(
        team_domain: &str,
        audiences: Vec<String>,
        groups_claim: Option<String>,
        max_stale: Duration,
    ) -> Result<CloudflareAccess> {
        let http = idp_client(team_domain)?;
        Ok(CloudflareAccess {
            team_domain: team_domain.trim_end_matches('/').to_string(),
            audiences,
            groups_claim,
            keys: Jwks::new(http, max_stale),
        })
    }

    pub fn keys(&self) -> &Jwks {
        &self.keys
    }

    fn certs_url(&self) -> String {
        format!("{}/cdn-cgi/access/certs", self.team_domain)
    }

    /// Verify an assertion; returns the claims.
    pub async fn verify(&self, token: &str) -> Result<Map<String, J>, JwtError> {
        verify(
            token,
            &self.keys,
            &self.certs_url(),
            &Expect {
                issuer: &self.team_domain,
                audiences: &self.audiences,
                algorithms: &[Algorithm::RS256],
                required: &["exp"],
            },
        )
        .await
    }

    /// The account an assertion names: the user's `email`, or a service token's
    /// `common_name` (its client id); `true` for a service token.
    pub fn account(claims: &Map<String, J>) -> Option<(String, bool)> {
        match name_claim(claims, "email") {
            Some(e) => Some((e, false)),
            None => name_claim(claims, "common_name").map(|c| (c, true)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    /// A body over the cap fails, with or without a `Content-Length`.
    #[tokio::test]
    async fn provider_bodies_are_capped() {
        use axum::body::Body;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let big = || vec![b' '; MAX_IDP_BODY + 1];
        let app = axum::Router::new()
            .route("/small", axum::routing::get(|| async { "{}" }))
            .route("/sized", axum::routing::get(move || async move { big() }))
            .route(
                "/chunked",
                axum::routing::get(move || async move {
                    let chunks = (0..17).map(|_| Ok::<_, std::io::Error>(vec![b' '; 64 * 1024]));
                    Body::from_stream(futures_util::stream::iter(chunks))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = idp_client(&base).unwrap();
        let ok: J = get_json(&http, &format!("{base}/small")).await.unwrap();
        assert_eq!(ok, json!({}));
        for path in ["sized", "chunked"] {
            let e = get_json::<J>(&http, &format!("{base}/{path}"))
                .await
                .unwrap_err();
            assert!(format!("{e:#}").contains("larger than"), "{path}: {e:#}");
        }
    }

    /// A provider of an empty key set that can be down or slow, and a cache of its keys.
    struct Provider {
        url: String,
        down: Arc<AtomicBool>,
        hits: Arc<AtomicUsize>,
        keys: Arc<Jwks>,
    }

    const MAX_STALE: Duration = Duration::from_secs(24 * 3600);

    async fn provider(delay: Duration) -> Provider {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (down, hits) = (Arc::<AtomicBool>::default(), Arc::<AtomicUsize>::default());
        let (d, h) = (down.clone(), hits.clone());
        let answer = move || {
            h.fetch_add(1, Ordering::Relaxed);
            let down = d.load(Ordering::Relaxed);
            async move {
                tokio::time::sleep(delay).await;
                if down {
                    Err(axum::http::StatusCode::BAD_GATEWAY)
                } else {
                    Ok(axum::Json(json!({ "keys": [] })))
                }
            }
        };
        let app = axum::Router::new().route("/jwks", axum::routing::get(answer));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Provider {
            url: format!("{base}/jwks"),
            down,
            hits,
            keys: Arc::new(Jwks::new(idp_client(&base).unwrap(), MAX_STALE)),
        }
    }

    impl Provider {
        fn down(&self, down: bool) {
            self.down.store(down, Ordering::Relaxed);
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::Relaxed)
        }

        fn advance(&self, d: Duration) {
            *self.keys.0.skew.lock() += d;
        }

        async fn get(&self) -> Fetched {
            self.keys.get(&self.url).await
        }

        /// Wait for a fetch that runs beside the requests.
        async fn settled(&self) {
            let fetch = self.keys.0.state.lock().fetch.clone();
            if let Some(f) = fetch {
                let _ = finished(f).await;
            }
        }
    }

    #[test]
    fn backoff_doubles_up_to_a_minute() {
        let secs: Vec<u64> = (1..=8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(backoff(u32::MAX), JWKS_MAX_BACKOFF);
    }

    #[tokio::test]
    async fn stale_keys_expire_and_recover() {
        let p = provider(Duration::ZERO).await;
        let first = p.get().await.unwrap();
        p.advance(JWKS_REFRESH - Duration::from_secs(60));
        assert!(Arc::ptr_eq(&p.get().await.unwrap(), &first));
        assert_eq!(p.hits(), 1);
        // the refresh fails, and the keys go on verifying
        p.down(true);
        p.advance(Duration::from_secs(120));
        assert!(Arc::ptr_eq(&p.get().await.unwrap(), &first));
        assert_eq!(p.hits(), 2);
        let s = p.keys.stats();
        assert!(s.failing && s.failed == 1 && s.fetched == 1, "{s:?}");
        assert!(s.age.unwrap() > JWKS_REFRESH);
        // right up to the limit, and not beyond it
        p.advance(MAX_STALE - s.age.unwrap() - Duration::from_secs(60));
        assert!(Arc::ptr_eq(&p.get().await.unwrap(), &first));
        p.settled().await;
        p.advance(Duration::from_secs(61));
        assert!(p.get().await.is_err());
        assert!(p.keys.newer(&p.url, &first).await.is_err());
        // the provider is back: the first attempt after the backoff finds out
        p.down(false);
        p.advance(JWKS_MAX_BACKOFF);
        let again = p.get().await.unwrap();
        assert!(!Arc::ptr_eq(&again, &first));
        let s = p.keys.stats();
        assert!(
            !s.failing && s.age.unwrap() < Duration::from_secs(60),
            "{s:?}"
        );
    }

    /// Without the fetch, the limit alone refuses the keys.
    #[tokio::test]
    async fn a_failed_refresh_does_not_revive_expired_keys() {
        let p = provider(Duration::ZERO).await;
        p.get().await.unwrap();
        p.down(true);
        p.advance(MAX_STALE);
        assert!(p.get().await.is_err());
        assert_eq!(p.hits(), 2);
    }

    #[tokio::test]
    async fn failures_back_off() {
        let p = provider(Duration::ZERO).await;
        p.down(true);
        for n in 1..=4 {
            // one attempt, and nothing more until its backoff is over
            for _ in 0..5 {
                assert!(p.get().await.is_err());
            }
            assert_eq!(p.hits(), n);
            p.advance(backoff(n as u32));
        }
        p.down(false);
        p.get().await.unwrap();
        assert_eq!(p.hits(), 5);
        // a success ends the backoff: the next failure waits a second again
        p.down(true);
        p.advance(JWKS_REFRESH);
        p.get().await.unwrap();
        let st = p.keys.0.state.lock();
        assert_eq!(st.failures, 1);
        assert!(st.waits(p.keys.0.now()).unwrap() <= JWKS_BACKOFF);
    }

    /// In an outage requests get the cached keys at once, and the fetch that finds the
    /// provider again runs beside them.
    #[tokio::test]
    async fn an_outage_does_not_hold_requests_up() {
        let p = provider(Duration::from_millis(500)).await;
        let first = p.get().await.unwrap();
        p.down(true);
        p.advance(JWKS_REFRESH);
        p.get().await.unwrap();
        p.down(false);
        p.advance(JWKS_MAX_BACKOFF);
        assert!(Arc::ptr_eq(&p.get().await.unwrap(), &first));
        assert!(p.keys.0.state.lock().fetch.is_some());
        p.settled().await;
        assert!(!Arc::ptr_eq(&p.get().await.unwrap(), &first));
        assert!(!p.keys.stats().failing);
        assert_eq!(p.hits(), 3);
    }

    #[tokio::test]
    async fn requests_share_a_fetch() {
        for down in [false, true] {
            let p = provider(Duration::from_millis(300)).await;
            p.down(down);
            // the request that starts the fetch goes away
            let started = tokio::time::timeout(Duration::from_millis(50), p.get()).await;
            assert!(started.is_err());
            let mut all = tokio::task::JoinSet::new();
            for _ in 0..50 {
                let (keys, url) = (p.keys.clone(), p.url.clone());
                all.spawn(async move { keys.get(&url).await.is_err() });
            }
            while let Some(failed) = all.join_next().await {
                assert_eq!(failed.unwrap(), down);
            }
            assert_eq!(p.hits(), 1);
        }
    }

    #[tokio::test]
    async fn unknown_key_ids_are_throttled() {
        let p = provider(Duration::ZERO).await;
        let first = p.get().await.unwrap();
        // a fetch that fails backs off, and does not count as the one of five minutes
        p.down(true);
        assert!(p.keys.newer(&p.url, &first).await.is_err());
        assert!(p.keys.newer(&p.url, &first).await.is_err());
        assert_eq!(p.hits(), 2);
        // the cached keys verify what they can
        assert!(p.get().await.is_ok());
        p.down(false);
        p.advance(JWKS_BACKOFF);
        let second = p.keys.newer(&p.url, &first).await.unwrap().unwrap();
        assert_eq!(p.hits(), 3);
        // a request that still holds the first set gets the new one without a fetch
        let same = p.keys.newer(&p.url, &first).await.unwrap().unwrap();
        assert!(Arc::ptr_eq(&same, &second));
        assert!(p.keys.newer(&p.url, &second).await.unwrap().is_none());
        assert_eq!(p.hits(), 3);
        p.advance(JWKS_MIN_REFRESH);
        assert!(p.keys.newer(&p.url, &second).await.unwrap().is_some());
        assert_eq!(p.hits(), 4);
    }

    #[test]
    fn key_metrics() {
        let mut o = String::new();
        render_jwks_metrics(&mut o, &[]);
        assert_eq!(o, "");
        let stats = JwksStats {
            age: Some(Duration::from_secs(90)),
            max_stale: MAX_STALE,
            failing: true,
            fetched: 2,
            failed: 3,
        };
        let never = JwksStats {
            age: None,
            ..stats.clone()
        };
        render_jwks_metrics(&mut o, &[("oidc", stats), ("cloudflare", never)]);
        for line in [
            "sparkles_auth_jwks_age_seconds{provider=\"oidc\"} 90",
            "sparkles_auth_jwks_max_stale_seconds{provider=\"oidc\"} 86400",
            "sparkles_auth_jwks_failing{provider=\"cloudflare\"} 1",
            "sparkles_auth_jwks_fetches_total{provider=\"oidc\",result=\"ok\"} 2",
            "sparkles_auth_jwks_fetches_total{provider=\"oidc\",result=\"error\"} 3",
        ] {
            assert!(o.lines().any(|l| l == line), "{line}\n{o}");
        }
        assert!(!o.contains("age_seconds{provider=\"cloudflare\"}"), "{o}");
    }

    #[test]
    fn shapes() {
        assert!(looks_like_jwt("eyJh.eyJi.c2ln"));
        assert!(!looks_like_jwt("eyJh.eyJi."));
        assert!(!looks_like_jwt("eyJh.eyJi"));
        assert!(!looks_like_jwt("a.b.c.d"));
        assert!(!looks_like_jwt("spk_abc"));
        assert!(!looks_like_jwt("a+b.c.d"));
        assert!(!looks_like_jwt(&format!(
            "a.b.{}",
            "c".repeat(MAX_TOKEN_LEN)
        )));
    }

    #[test]
    fn claims() {
        let c = json!({ "scope": "openid sparkles", "scp": ["a"], "email": "x@y", "bad": "a\nb" });
        let c = c.as_object().unwrap();
        assert_eq!(scopes(c), ["openid", "sparkles", "a"]);
        assert_eq!(name_claim(c, "email").as_deref(), Some("x@y"));
        assert_eq!(name_claim(c, "bad"), None);
        assert_eq!(name_claim(c, "none"), None);
        assert_eq!(strings(Some(&json!(["a", 1, "b"]))), ["a", "b"]);
        assert_eq!(strings(Some(&json!("a"))), ["a"]);
        let cf = json!({ "common_name": "abc.access" });
        assert_eq!(
            CloudflareAccess::account(cf.as_object().unwrap()),
            Some(("abc.access".into(), true))
        );
    }
}
