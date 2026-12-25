//! The scheme a request came over.
//!
//! Cookie attributes, the origin check and the URLs the server writes into its answers
//! depend on whether the client used HTTPS. They read `X-Forwarded-Proto`, which any client
//! can send, so [`settle`] decides what that header says before anything reads it.
//!
//! * A connection of the server's own TLS listener is `https`, whatever the header says.
//! * A trusted proxy ([`crate::auth::trusted_proxy`]) names the scheme.
//! * Any other peer names nothing, and the header is removed. A request without it came
//!   over an unknown scheme, since TLS may end at a proxy that the server was not told of.

use crate::auth::Peer;
use crate::ratelimit::peer_addr;
use crate::state::AppState;
use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use axum::response::Response;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// The scheme that the last proxy named: the last value of the last header, which is the
/// one that a proxy appending to what it received has written.
fn forwarded(h: &HeaderMap) -> Option<&'static str> {
    let last = h.get_all(X_FORWARDED_PROTO).iter().next_back()?;
    let last = last.to_str().ok()?.rsplit(',').next()?.trim();
    ["https", "http"]
        .into_iter()
        .find(|s| last.eq_ignore_ascii_case(s))
}

/// Leave `X-Forwarded-Proto` as `https`, `http` or absent, by what the server knows of the
/// connection. Runs before every layer that reads the header.
pub async fn settle(State(st): State<Arc<AppState>>, mut req: Request) -> Request {
    let native = matches!(
        req.extensions().get::<ConnectInfo<Peer>>(),
        Some(ConnectInfo(Peer::Tls(..)))
    );
    let sent = req.headers().contains_key(X_FORWARDED_PROTO);
    let scheme = if native {
        Some("https")
    } else if !sent {
        return req;
    } else if peer_addr(&req).is_some_and(|p| crate::auth::trusted_proxy(&st, p)) {
        forwarded(req.headers())
    } else {
        warn_untrusted(&req);
        None
    };
    match scheme {
        Some(s) => {
            req.headers_mut()
                .insert(X_FORWARDED_PROTO, HeaderValue::from_static(s));
        }
        None => {
            req.headers_mut().remove(X_FORWARDED_PROTO);
        }
    }
    req
}

fn warn_untrusted(req: &Request) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let peer = peer_addr(req);
    tracing::warn!(
        target: "sparkles::scheme",
        ?peer,
        "ignored X-Forwarded-Proto from a peer that is not a trusted proxy (warned once). \
         If a reverse proxy sent it, name the proxy with --rate-limit-trusted-proxy or set \
         server.public_url"
    );
}

/// Add `Strict-Transport-Security` to every response of `app`, errors included.
pub fn with_hsts(app: Router, max_age: u64) -> Router {
    let value = HeaderValue::from_str(&format!("max-age={max_age}")).expect("digits");
    app.layer(axum::middleware::map_response(move |mut r: Response| {
        let value = value.clone();
        async move {
            r.headers_mut()
                .insert(header::STRICT_TRANSPORT_SECURITY, value);
            r
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_proxy_names_the_scheme() {
        let of = |values: &[&str]| {
            let mut h = HeaderMap::new();
            for v in values {
                h.append(X_FORWARDED_PROTO, v.parse().unwrap());
            }
            forwarded(&h)
        };
        assert_eq!(of(&["https"]), Some("https"));
        assert_eq!(of(&["HTTPS"]), Some("https"));
        assert_eq!(of(&["https, http"]), Some("http"));
        assert_eq!(of(&["http", "https"]), Some("https"));
        for none in [&[][..], &[""], &["ftp"], &["https,"], &["https://evil"]] {
            assert_eq!(of(none), None, "{none:?}");
        }
    }
}
