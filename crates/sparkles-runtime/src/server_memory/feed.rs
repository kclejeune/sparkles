//! Admission for timed observations sent as SPARQL updates. A source advances only
//! after its previous write finishes. Different sources can share a durable fence.
//! Refuse overlapping attempts instead of parking a worker or a query grant in a
//! per-source queue. A disconnected request leaves its permit with the actual writer.
use super::{AppState, initial_grant};
use crate::http::{ApiError, ApiResult, err_code};
use axum::http::{HeaderMap, StatusCode};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;

pub(super) const SOURCE: &str = "sparkles-write-source";
const MAX_ACTIVE: usize = 32;

#[derive(Clone, Eq, PartialEq, Hash)]
struct Key {
    branch: uuid::Uuid,
    principal: String,
    source: String,
}

#[derive(Clone, Default)]
pub(super) struct Feeds(Arc<Mutex<HashSet<Key>>>);

pub struct Permit {
    feeds: Feeds,
    key: Key,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.feeds.0.lock().remove(&self.key);
    }
}

pub(super) fn busy() -> ApiError {
    err_code(
        StatusCode::SERVICE_UNAVAILABLE,
        "write-backpressure",
        "another write from this source is active or the observation feed is full",
    )
}

impl Feeds {
    fn enter(&self, key: Key, limit: usize) -> ApiResult<Permit> {
        let mut active = self.0.lock();
        if active.len() >= limit || !active.insert(key.clone()) {
            return Err(busy());
        }
        Ok(Permit {
            feeds: self.clone(),
            key,
        })
    }
}

/// Check before both pool and per-source admission, including when full.
pub(super) fn identifier(headers: &HeaderMap) -> ApiResult<Option<&str>> {
    let mut values = headers.get_all(SOURCE).iter();
    let Some(source) = values.next() else {
        return Ok(None);
    };
    let source = source.as_bytes();
    if values.next().is_some()
        || !(1..=128).contains(&source.len())
        || !source
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(b))
    {
        return Err(ApiError::bad_request(
            "Sparkles-Write-Source must be a single identifier of 1 to 128 ASCII letters, digits, dots, underscores, colons or hyphens",
        ));
    }
    Ok(Some(std::str::from_utf8(source).expect("ASCII")))
}

/// Take at most half the pool's initial grants for concurrently executing feed writes,
/// allowing one writer even on a pool sized for a single request. The pool still checks
/// actual growth and all ordinary query and update limits apply.
pub fn admit(
    st: &AppState,
    ds: &crate::state::Dataset,
    principal: &crate::auth::Principal,
    headers: &HeaderMap,
) -> ApiResult<Option<Permit>> {
    let Some(source) = identifier(headers)? else {
        return Ok(None);
    };
    let limit = st.catalog.pool().map_or(MAX_ACTIVE, |pool| {
        (pool.capacity() / initial_grant(st, pool).max(1) / 2).clamp(1, MAX_ACTIVE as u64) as usize
    });
    let key = Key {
        branch: ds.store.branch_id(),
        principal: principal.rate_key(),
        source: source.to_owned(),
    };
    st.admission.feeds.enter(key, limit).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_sources_are_bounded_and_reclaimed() {
        let feeds = Feeds::default();
        let key = |principal: &str, source: &str| Key {
            branch: uuid::Uuid::nil(),
            principal: principal.into(),
            source: source.into(),
        };
        let first = feeds.enter(key("alice", "one"), 2).ok().unwrap();
        assert!(feeds.enter(key("alice", "one"), 2).is_err());
        let second = feeds.enter(key("bob", "one"), 2).ok().unwrap();
        assert!(feeds.enter(key("alice", "two"), 2).is_err());
        drop(first);
        let next = feeds.enter(key("alice", "two"), 2).ok().unwrap();
        drop((second, next));
        assert!(feeds.0.lock().is_empty());
    }
}
