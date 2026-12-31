//! UI sessions: `<data>/auth/sessions.json` (hashed ids), the session key, signed
//! cookies and CSRF tokens.
//!
//! A session ends at its absolute expiry (`session.ttl` after the login) and, with
//! `session.idle_timeout`, once it has not been used for that long. The time of last use
//! is kept in memory and written with the next write of the store, the hourly prune and
//! at graceful shutdown.

use super::store::{self, parse_rfc3339, rfc3339};
use super::{Identity, Kind, crypto};
use anyhow::{Context, Result, bail};
use axum::http::{HeaderMap, HeaderValue, header};
use base64::Engine;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sparkles::access::authority::AuthorityRegistry;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Sessions kept at most. When the store is full, the owner that holds the most loses its
/// oldest, never anyone else.
pub const MAX_SESSIONS: usize = 10_000;
/// Sessions one owner keeps at most (a user, an OIDC or proxy identity; a token login
/// counts for the token's owner): a new one ends the owner's oldest, so that no one can
/// push the others' sessions out.
pub const MAX_SESSIONS_PER_OWNER: usize = 50;

/// Subkeys derived from the session key file.
pub struct Keys {
    cookie: [u8; 32],
    csrf: [u8; 32],
}

impl Keys {
    /// Read the key file, creating it (64 random bytes, base64, mode 0600) when absent.
    pub fn load_or_create(path: &Path) -> Result<Keys> {
        let key = match std::fs::read_to_string(path) {
            Ok(text) => base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .with_context(|| format!("{}: not base64", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let k = crypto::random_bytes(64);
                if let Some(dir) = path.parent() {
                    store::private_dir(dir)?;
                }
                store::write_private(
                    path,
                    base64::engine::general_purpose::STANDARD
                        .encode(&k)
                        .as_bytes(),
                )?;
                k
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if key.len() < 32 {
            bail!(
                "{}: the session key must be at least 32 bytes",
                path.display()
            );
        }
        Ok(Keys {
            cookie: crypto::hmac_sha256(&key, b"cookie"),
            csrf: crypto::hmac_sha256(&key, b"csrf"),
        })
    }

    /// `value.signature`, both base64url.
    pub fn sign(&self, name: &str, value: &str) -> String {
        let sig = crypto::hmac_sha256(&self.cookie, format!("{name}={value}").as_bytes());
        format!("{value}.{}", crypto::b64url(&sig))
    }

    /// The value of a signed cookie, if the signature is valid.
    pub fn verify<'a>(&self, name: &str, signed: &'a str) -> Option<&'a str> {
        let (value, sig) = signed.rsplit_once('.')?;
        let want = crypto::hmac_sha256(&self.cookie, format!("{name}={value}").as_bytes());
        crypto::ct_eq(crypto::b64url(&want).as_bytes(), sig.as_bytes()).then_some(value)
    }

    /// The CSRF token bound to a session id or a proxy principal.
    pub fn csrf(&self, binding: &str) -> String {
        crypto::b64url(&crypto::hmac_sha256(&self.csrf, binding.as_bytes()))
    }
}

/// How a session was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    Oidc,
    Password,
    Token,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Oidc => "oidc",
            Method::Password => "password",
            Method::Token => "token",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    /// `sha256:<hex>` of the session id
    pub id: String,
    pub method: Method,
    pub principal: Identity,
    /// a token login: the session dies with the token
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    pub created: String,
    pub expires: String,
    /// the last request made with the session (as of the last write of the store)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    /// an OIDC login: the provider's session id (`sid`) and subject (`sub`), which a
    /// back-channel logout names
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    /// creation order (memory only; `created` has whole seconds)
    #[serde(skip)]
    seq: u64,
}

impl SessionRecord {
    pub fn expires_at(&self) -> i64 {
        parse_rfc3339(&self.expires).unwrap_or(0)
    }

    /// When the session was last used, as far as this record knows.
    fn seen_at(&self) -> i64 {
        self.last_seen
            .as_deref()
            .and_then(parse_rfc3339)
            .unwrap_or_else(|| parse_rfc3339(&self.created).unwrap_or(0))
    }

    /// When the session ends: its absolute expiry, or `idle` seconds after its last use
    /// when that comes first.
    pub fn ends_at(&self, idle: Option<i64>) -> i64 {
        self.ends_at_with_seen(idle, None)
    }

    fn ends_at_with_seen(&self, idle: Option<i64>, seen: Option<i64>) -> i64 {
        let abs = self.expires_at();
        match idle {
            Some(i) => abs.min(seen.unwrap_or_else(|| self.seen_at()).saturating_add(i)),
            None => abs,
        }
    }

    fn owner(&self) -> String {
        self.principal.log_name()
    }
}

pub struct SessionStore {
    path: PathBuf,
    authority: Arc<AuthorityRegistry>,
    inner: Mutex<HashMap<[u8; 32], SessionRecord>>,
    /// last use of sessions since the last write (Unix seconds)
    seen: Mutex<HashMap<[u8; 32], i64>>,
    /// ID tokens of OIDC sessions (memory only), for RP-initiated logout
    id_tokens: Mutex<HashMap<[u8; 32], String>>,
    next_seq: AtomicU64,
    /// [`MAX_SESSIONS`] and [`MAX_SESSIONS_PER_OWNER`]
    caps: (usize, usize),
    /// a write failed, so the file differs from `inner`: the next write is due even
    /// when it changes nothing (read and set under the lock of `inner`)
    unsaved: AtomicBool,
}

struct SessionCreation {
    method: Method,
    principal: Identity,
    token_id: Option<String>,
    now: i64,
    expires: i64,
    sid: Option<String>,
    sub: Option<String>,
}

/// The authority fence a session issuance holds.
enum Fence<'a> {
    Issue(sparkles::access::authority::AuthorityIssue<'a>),
    Revocation(sparkles::access::authority::AuthorityRevocation<'a>),
}

/// Drop the oldest session of the owner that holds the most (of those tied, the one
/// with the oldest session); returns its digest.
fn evict_one(map: &mut HashMap<[u8; 32], SessionRecord>) -> Option<[u8; 32]> {
    // owner → (sessions, oldest seq, its digest)
    let mut owners: HashMap<String, (usize, u64, [u8; 32])> = HashMap::new();
    for (k, s) in map.iter() {
        let e = owners.entry(s.owner()).or_insert((0, u64::MAX, *k));
        e.0 += 1;
        if s.seq < e.1 {
            (e.1, e.2) = (s.seq, *k);
        }
    }
    let (_, _, k) = owners
        .into_values()
        .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))?;
    map.remove(&k);
    Some(k)
}

fn digest_of(id: &str) -> Option<[u8; 32]> {
    super::config::parse_token_hash(id)
}

impl SessionStore {
    #[cfg(test)]
    pub fn open(path: PathBuf, now: i64) -> Result<SessionStore> {
        Self::open_with_registry(path, now, Arc::new(AuthorityRegistry::default()))
    }

    pub(super) fn open_with_registry(
        path: PathBuf,
        now: i64,
        authority: Arc<AuthorityRegistry>,
    ) -> Result<SessionStore> {
        let mut map = HashMap::new();
        // the file lists them by creation
        let records = store::read_records::<SessionRecord>(&path, "sessions")?;
        for (seq, mut s) in records.into_iter().enumerate() {
            let d =
                digest_of(&s.id).with_context(|| format!("{}: bad session id", path.display()))?;
            s.seq = seq as u64;
            if s.expires_at() > now {
                map.insert(d, s);
            }
        }
        let next = map.values().map(|s| s.seq + 1).max().unwrap_or(0);
        Ok(SessionStore {
            path,
            authority,
            inner: Mutex::new(map),
            seen: Mutex::new(HashMap::new()),
            id_tokens: Mutex::new(HashMap::new()),
            next_seq: AtomicU64::new(next),
            unsaved: AtomicBool::new(false),
            caps: (MAX_SESSIONS, MAX_SESSIONS_PER_OWNER),
        })
    }

    /// Other caps than [`MAX_SESSIONS`] and [`MAX_SESSIONS_PER_OWNER`] (tests).
    #[cfg(test)]
    pub fn with_caps(mut self, total: usize, per_owner: usize) -> SessionStore {
        self.caps = (total, per_owner);
        self
    }

    /// Write the store, with the times of last use noted since the last write.
    fn save(&self, map: &mut HashMap<[u8; 32], SessionRecord>) -> Result<()> {
        for (k, t) in std::mem::take(&mut *self.seen.lock()) {
            if let Some(r) = map.get_mut(&k) {
                r.last_seen = Some(rfc3339(t));
            }
        }
        let mut sessions: Vec<&SessionRecord> = map.values().collect();
        sessions.sort_by_key(|s| s.seq);
        let certs = sessions.iter().any(|s| s.principal.kind == Kind::Cert);
        self.unsaved.store(true, Ordering::Relaxed);
        store::write_records(&self.path, "sessions", &sessions, certs)?;
        self.unsaved.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Whether an earlier write failed and none succeeded since.
    fn unsaved(&self) -> bool {
        self.unsaved.load(Ordering::Relaxed)
    }

    /// Start a session; returns the raw session id (the cookie value before signing).
    #[cfg(test)]
    pub fn create(
        &self,
        method: Method,
        principal: Identity,
        token_id: Option<String>,
        now: i64,
        expires: i64,
    ) -> Result<(String, [u8; 32])> {
        self.create_oidc(method, principal, token_id, now, expires, None, None, None)
    }

    /// Create from one original successful authentication generation. The
    /// comparison happens under the shared issue fence, so it fails with
    /// [`AuthorityChanged`](super::store::AuthorityChanged) only when an exclusive
    /// authority update completed after that authentication.
    pub(super) fn create_checked(
        &self,
        original_generation: u64,
        method: Method,
        principal: Identity,
        token_id: Option<String>,
        now: i64,
        expires: i64,
    ) -> Result<(String, [u8; 32])> {
        self.create_session(
            SessionCreation {
                method,
                principal,
                token_id,
                now,
                expires,
                sid: None,
                sub: None,
            },
            Some(original_generation),
        )
    }

    /// Start an OIDC session, remembering the provider's `sid` and `sub` for
    /// back-channel logout. With `original_generation`, the generation whose policy
    /// admitted the identity, it fails like
    /// [`create_checked`](Self::create_checked) when an exclusive authority update
    /// completed since then.
    #[allow(clippy::too_many_arguments)]
    pub fn create_oidc(
        &self,
        method: Method,
        principal: Identity,
        token_id: Option<String>,
        now: i64,
        expires: i64,
        sid: Option<String>,
        sub: Option<String>,
        original_generation: Option<u64>,
    ) -> Result<(String, [u8; 32])> {
        self.create_session(
            SessionCreation {
                method,
                principal,
                token_id,
                now,
                expires,
                sid,
                sub,
            },
            original_generation,
        )
    }

    fn create_session(
        &self,
        input: SessionCreation,
        original_generation: Option<u64>,
    ) -> Result<(String, [u8; 32])> {
        let SessionCreation {
            method,
            principal,
            token_id,
            now,
            expires,
            sid,
            sub,
        } = input;
        let raw = crypto::random_token(32);
        let digest = crypto::sha256(raw.as_bytes());
        let mut rec = SessionRecord {
            id: format!("sha256:{}", crypto::hex(&digest)),
            method,
            principal,
            token_id,
            created: rfc3339(now),
            expires: rfc3339(expires),
            last_seen: None,
            sid,
            sub,
            seq: 0,
        };
        let (max, per_owner) = self.caps;
        // Issuance changes no other principal's rights, so it shares the fence. An
        // issuance that must evict sessions revokes them, so it starts again under the
        // exclusive revocation fence, ordered against the publications they authorized.
        let mut exclusive = false;
        loop {
            let fence = if exclusive {
                Fence::Revocation(self.authority.begin_revocation())
            } else {
                Fence::Issue(self.authority.begin_issue())
            };
            let generation = match &fence {
                Fence::Issue(g) => g.generation(),
                Fence::Revocation(g) => g.generation(),
            };
            if original_generation.is_some_and(|original| original != generation) {
                return Err(super::store::AuthorityChanged.into());
            }
            let mut map = self.inner.lock();
            map.retain(|_, s| s.expires_at() > now);
            // the owner's oldest sessions beyond its cap
            let owner = rec.owner();
            let mut mine: Vec<(u64, [u8; 32])> = map
                .iter()
                .filter(|(_, s)| s.owner() == owner)
                .map(|(k, s)| (s.seq, *k))
                .collect();
            let excess = (mine.len() + 1).saturating_sub(per_owner.max(1));
            if !exclusive && (excess > 0 || map.len() >= max.max(1)) {
                drop(map);
                drop(fence);
                exclusive = true;
                continue;
            }
            rec.seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            let mut ended = Vec::new();
            mine.sort_unstable();
            for (_, k) in mine.into_iter().take(excess) {
                map.remove(&k);
                ended.push(k);
            }
            // a full store: the biggest owner's oldest
            while map.len() >= max.max(1) {
                match evict_one(&mut map) {
                    Some(k) => ended.push(k),
                    None => break,
                }
            }
            map.insert(digest, rec);
            let saved = self.save(&mut map);
            drop(map);
            let mut ids = self.id_tokens.lock();
            let mut seen = self.seen.lock();
            for k in ended {
                ids.remove(&k);
                seen.remove(&k);
            }
            drop(ids);
            drop(fence);
            saved?;
            return Ok((raw, digest));
        }
    }

    /// A live session: before its absolute expiry and, with an `idle` timeout, used
    /// within it. Using it moves its last use to `now`; the returned record has it.
    pub fn get(&self, digest: &[u8; 32], now: i64, idle: Option<i64>) -> Option<SessionRecord> {
        let mut rec = self.inner.lock().get(digest).cloned()?;
        let mut seen = self.seen.lock();
        if let Some(t) = seen.get(digest) {
            rec.last_seen = Some(rfc3339(*t));
        }
        if rec.ends_at(idle) <= now {
            return None;
        }
        seen.insert(*digest, now);
        rec.last_seen = Some(rfc3339(now));
        Some(rec)
    }

    /// Whether the session is still stored. Ending a session revokes only that
    /// credential: streams bound to it check this instead of the global generation.
    pub fn contains(&self, digest: &[u8; 32]) -> bool {
        self.inner.lock().contains_key(digest)
    }

    /// End a session. On an error it has ended in this process, but the file still holds
    /// it, so it would be live again after a restart. The next call that writes the store,
    /// which includes the hourly [`prune`](Self::prune), then removes it there too.
    pub fn remove(&self, digest: &[u8; 32]) -> Result<Option<SessionRecord>> {
        // Ordered against publications authorized by the session (see the token store).
        let _revocation = self.authority.begin_revocation();
        self.id_tokens.lock().remove(digest);
        self.seen.lock().remove(digest);
        let mut map = self.inner.lock();
        let r = map.remove(digest);
        if r.is_some() || self.unsaved() {
            self.save(&mut map)?;
        }
        Ok(r)
    }

    /// Whether a session has the provider session `sid`.
    pub fn has_sid(&self, sid: &str) -> bool {
        self.inner
            .lock()
            .values()
            .any(|s| s.method == Method::Oidc && s.sid.as_deref() == Some(sid))
    }

    /// End the OIDC sessions a back-channel logout names: the one with provider session
    /// `sid` (of subject `sub` when both are given), or every session of `sub`. Returns
    /// how many ended. An error means what it does for [`remove`](Self::remove).
    pub fn end_oidc(&self, sid: Option<&str>, sub: Option<&str>) -> Result<usize> {
        let _revocation = self.authority.begin_revocation();
        let mut map = self.inner.lock();
        let gone: Vec<[u8; 32]> = map
            .iter()
            .filter(|(_, s)| {
                s.method == Method::Oidc
                    && match (sid, sub) {
                        (Some(i), u) => {
                            s.sid.as_deref() == Some(i)
                                && u.is_none_or(|u| s.sub.as_deref() == Some(u))
                        }
                        (None, Some(u)) => s.sub.as_deref() == Some(u),
                        (None, None) => false,
                    }
            })
            .map(|(k, _)| *k)
            .collect();
        for k in &gone {
            map.remove(k);
        }
        let saved = if gone.is_empty() && !self.unsaved() {
            Ok(())
        } else {
            self.save(&mut map)
        };
        drop(map);
        let (mut ids, mut seen) = (self.id_tokens.lock(), self.seen.lock());
        for k in &gone {
            ids.remove(k);
            seen.remove(k);
        }
        saved.map(|()| gone.len())
    }

    /// Write the store when an earlier write failed and none succeeded since, so that the
    /// sessions which ended meanwhile stay ended after a restart.
    pub fn retry_save(&self) -> Result<()> {
        let mut map = self.inner.lock();
        if self.unsaved() {
            self.save(&mut map)?;
        }
        Ok(())
    }

    /// Record the groups an identity has now in its sessions (an OIDC login refreshed
    /// them). Returns how many sessions changed. On an error they have the new groups in
    /// this process but not in the file, and the next call writes the store again.
    pub fn refresh_groups(&self, who: &Identity) -> Result<usize> {
        if !self.inner.lock().values().any(|session| {
            session.principal.kind == who.kind
                && session.principal.name == who.name
                && session.principal.groups != who.groups
        }) {
            return self.retry_save().map(|()| 0);
        }
        self.store_groups(who)
    }

    /// The part of [`refresh_groups`](Self::refresh_groups) under the authority fence.
    /// Another refresh may have changed the groups since the caller compared them, and its
    /// write may have failed, so a store with nothing left to change can still need one.
    fn store_groups(&self, who: &Identity) -> Result<usize> {
        let _update = self.authority.begin_update();
        let mut map = self.inner.lock();
        let mut n = 0;
        for s in map.values_mut() {
            if s.principal.kind == who.kind
                && s.principal.name == who.name
                && s.principal.groups != who.groups
            {
                s.principal.groups = who.groups.clone();
                n += 1;
            }
        }
        if n > 0 || self.unsaved() {
            self.save(&mut map)?;
        }
        Ok(n)
    }

    pub fn set_id_token(&self, digest: [u8; 32], t: String) {
        self.id_tokens.lock().insert(digest, t);
    }

    pub fn id_token(&self, digest: &[u8; 32]) -> Option<String> {
        self.id_tokens.lock().get(digest).cloned()
    }

    /// Drop expired and idle sessions, and write the times of last use (hourly).
    /// Lookups already refuse these sessions, so pruning them changes no rights
    /// and leaves the authority generation unchanged.
    pub fn prune(&self, now: i64, idle: Option<i64>) -> Result<()> {
        let mut map = self.inner.lock();
        let before = map.len();
        let seen = self.seen.lock().clone();
        map.retain(|k, s| s.ends_at_with_seen(idle, seen.get(k).copied()) > now);
        if map.len() != before || !seen.is_empty() || self.unsaved() {
            self.save(&mut map)?;
        }
        Ok(())
    }

    /// Write the times of last use not yet written (graceful shutdown).
    pub fn flush(&self) -> Result<()> {
        let mut map = self.inner.lock();
        if self.seen.lock().is_empty() && !self.unsaved() {
            return Ok(());
        }
        self.save(&mut map)
    }

    pub fn active(&self, now: i64) -> usize {
        self.inner
            .lock()
            .values()
            .filter(|s| s.expires_at() > now)
            .count()
    }
}

/// The value of cookie `name` in the request's `Cookie` headers.
pub fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim_matches('"'))
}

/// Cookie attributes of this deployment: `__Host-` names and `Secure` over https.
#[derive(Clone, Copy, Debug)]
pub struct CookieMode {
    pub secure: bool,
}

impl CookieMode {
    pub fn name(self, base: &str) -> String {
        if self.secure {
            format!("__Host-{base}")
        } else {
            base.to_string()
        }
    }

    /// A `Set-Cookie` value (`Max-Age=0` clears it).
    pub fn set(self, base: &str, value: &str, max_age: i64) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{}={value}; HttpOnly{secure}; SameSite=Lax; Path=/; Max-Age={max_age}",
            self.name(base)
        ))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
