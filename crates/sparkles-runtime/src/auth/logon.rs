//! Credentials that do not come with an HTTP request, such as those of a Bolt `LOGON`
//! (spec F29 §5). They resolve like an `Authorization` header and count against the same
//! limits.

use super::{Peer, Principal};
use crate::state::AppState;
use axum::http::HeaderValue;
use std::sync::Arc;

/// Why a logon was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// wrong, unknown or revoked credentials
    Invalid,
    Expired,
    /// the address spent its failures
    Limited,
    /// too many passwords are being verified, or the policy keeps changing
    Busy,
    /// the identity provider cannot be reached
    Provider,
    /// known, and not admitted
    NotAllowed,
}

/// Resolve the `Authorization` header `credentials`, or without one the client
/// certificate of `peer` or the anonymous principal. The answer holds under the access
/// epoch that the principal carries.
#[cfg(feature = "auth")]
pub async fn logon(
    st: &Arc<AppState>,
    peer: &Peer,
    credentials: Option<HeaderValue>,
) -> Result<Principal, Refusal> {
    use super::policy::{AUTH_ATTEMPTS, AuthError, Failure, VerifyBudget, authority_backoff};
    use crate::ratelimit::ClientKey;
    use axum::http::{HeaderMap, header};

    let Some(auth) = &st.auth else {
        return Ok(Principal::local());
    };
    let mut headers = HeaderMap::new();
    if let Some(v) = credentials {
        headers.insert(header::AUTHORIZATION, v);
    }
    // the certificate of a replication peer is no user
    let rostered = peer
        .client_spki_sha256()
        .and_then(|spki| st.replication.lookup_peer(&spki));
    let peer = match rostered {
        Some(_) => peer.without_cert(),
        None => peer.clone(),
    };
    let address = peer.tcp_addr().map(|a| a.ip());
    let admission = match (&st.rate_limit, address) {
        (Some(limits), Some(ip)) => limits.preauth(ip),
        _ => None,
    };
    let client = address.map(|ip| ClientKey::ip(ip).network());
    let budget = VerifyBudget::default();
    let mut attempt = 0;
    // an answer that overlaps a change of the policy is not used, as over HTTP
    let result = loop {
        if attempt > 0 {
            authority_backoff(attempt).await;
        }
        attempt += 1;
        let changed = AuthError {
            scheme: "session",
            failure: Failure::Changed,
        };
        let epoch = st.access_epoch();
        let result = if epoch & 1 == 0 {
            auth.authenticate(
                &headers,
                Some(&peer),
                admission.as_ref(),
                client.as_ref(),
                None,
                Some(&budget),
            )
            .await
        } else {
            Err(changed)
        };
        let stale = match &result {
            Err(e) if e.failure == Failure::Changed => true,
            Err(e) if matches!(e.failure, Failure::Limited | Failure::Busy) => false,
            Ok(a) => auth.epoch() != epoch || !auth.credential_live(&a.principal),
            Err(_) => auth.epoch() != epoch,
        };
        if !stale {
            break result.map(|a| (a.principal, epoch));
        }
        if attempt >= AUTH_ATTEMPTS {
            break Err(changed);
        }
    };
    let failed = matches!(
        &result,
        Err(e) if matches!(e.failure, Failure::Malformed | Failure::Invalid | Failure::Expired)
    );
    let exhausted = failed && admission.as_ref().is_some_and(|a| a.exhausted());
    if let Some(a) = &admission {
        a.finish(failed && !exhausted);
    }
    let (principal, epoch) = result.map_err(|mut e| {
        if exhausted {
            e.failure = Failure::Limited;
        }
        let refusal = match e.failure {
            Failure::Limited => Refusal::Limited,
            Failure::Busy | Failure::Changed => Refusal::Busy,
            Failure::Idp => Refusal::Provider,
            Failure::NotAllowed => Refusal::NotAllowed,
            Failure::Expired => Refusal::Expired,
            Failure::Malformed | Failure::Invalid | Failure::State => Refusal::Invalid,
        };
        auth.count_failure(e);
        refusal
    })?;
    // an anonymous user without grants has nothing to do here
    if principal.is_anonymous() && !principal.grants_datasets() {
        return Err(Refusal::Invalid);
    }
    Ok(principal.with_guard(st.graphrag_guard.clone(), epoch))
}

/// Everyone is the local principal of a server without the `auth` feature.
#[cfg(not(feature = "auth"))]
pub async fn logon(
    _: &Arc<AppState>,
    _: &Peer,
    _: Option<HeaderValue>,
) -> Result<Principal, Refusal> {
    Ok(Principal::local())
}
