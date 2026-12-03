//! The loaded policy, the auth state of the server, and authentication of requests.

use super::config::{self, FileConfig};
use super::jwt::{self, CloudflareAccess, JwtError};
use super::proxy::{Peer, ProxySettings};
use super::session::{CookieMode, Keys, Method, SessionStore};
use super::tokens::{TokenRecord, TokenStore};
use super::{
    Access, Grants, Identity, Kind, Level, Principal, PrincipalInfo, Scheme, ServerPerm, crypto,
    store,
};
use crate::ratelimit::{Admission, ClientKey};
use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use axum::http::{HeaderMap, header};
use base64::Engine;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Entries of the verified-credential cache, and how long they stay valid.
const CACHE_MAX: usize = 10_000;
const CACHE_TTL: Duration = Duration::from_secs(300);
/// How long a password verification may wait for a permit before `busy`.
const PERMIT_WAIT: Duration = Duration::from_secs(5);
/// Password verifications that may wait for a permit, per permit; more are refused at
/// once (`busy`) instead of queueing without bound.
const QUEUE_PER_PERMIT: usize = 4;
/// Password verifications (running and waiting) of one network (an IPv4 address, an
/// IPv6 /48) at most, at least this many: max(2, permits). Beyond it `busy`, so that one
/// network cannot fill the whole queue.
const MIN_PER_CLIENT: usize = 2;

/// Named limits of [`Auth::throttle`]: tokens minted per owner, device logins started per
/// client network, failed user-code lookups per client network and per owner.
pub const MINT: &str = "mint";
pub const DEVICE: &str = "device";
pub const DEVICE_CODE: &str = "device-code";
/// Clients the throttle tracks at most.
const THROTTLE_KEYS: usize = 10_000;

/// `count` per minute, `burst` at once.
fn per_minute(count: u32, burst: u32) -> crate::ratelimit::Limit {
    crate::ratelimit::Limit {
        rate: Some(crate::ratelimit::Rate {
            count,
            period: Duration::from_secs(60),
        }),
        burst: Some(burst),
        ..Default::default()
    }
}

/// The throttle's limits under `policy`: its mint rate; 20 device logins per address,
/// then two a minute (the pending grants of one address stay far below the server's cap);
/// 20 unknown user codes per client network and per owner, then two a minute.
fn throttle_config(policy: &Policy) -> crate::ratelimit::Config {
    let mut c = crate::ratelimit::Config {
        max_keys: Some(THROTTLE_KEYS),
        ..Default::default()
    };
    c.named
        .insert(MINT, (policy.mint_rate.clone(), "tokens minted"));
    c.named
        .insert(DEVICE, (per_minute(2, 20), "device logins started"));
    c.named
        .insert(DEVICE_CODE, (per_minute(2, 20), "unknown codes"));
    c
}

/// A static token from the configuration.
struct StaticToken {
    id: String,
    expires: Option<i64>,
    grants: Grants,
}

struct UserEntry {
    /// argon2id PHC string
    password: String,
    grants: Grants,
    /// the address an administrator set for the user
    email: Option<String>,
}

/// What [`Auth::on_vouched`] calls.
pub type VouchedHook = Arc<dyn Fn(&Identity, bool, &super::EmailClaim) + Send + Sync>;

/// Admission and role mapping of OIDC and proxy identities.
#[derive(Default)]
struct External {
    allowed_users: HashSet<String>,
    allowed_groups: HashSet<String>,
    default_roles: Vec<String>,
    group_roles: BTreeMap<String, Vec<String>>,
    user_roles: BTreeMap<String, Vec<String>>,
}

/// One validated configuration, swapped as a whole on reload.
pub struct Policy {
    pub realm: String,
    /// `server.public_url` without a trailing slash
    pub public_url: Option<String>,
    anonymous: Grants,
    users: HashMap<String, UserEntry>,
    static_tokens: HashMap<[u8; 32], StaticToken>,
    /// id, name, expiry and grants summary of each static token, for listings
    pub static_list: Vec<(String, String, Option<i64>, String)>,
    roles: HashMap<String, Grants>,
    /// the protections of triples, shared by every principal's grants
    protections: Option<Arc<super::Protections>>,
    external: External,
    pub default_ttl: i64,
    pub max_ttl: i64,
    /// unexpired minted tokens per owner at most
    pub max_tokens_per_owner: usize,
    /// tokens an owner may mint
    pub mint_rate: crate::ratelimit::Limit,
    pub session_ttl: i64,
    /// a session unused for this long ends
    pub session_idle: Option<i64>,
    /// `POST /$/auth/login` accepts `{token}` (`[session] token_login`)
    pub token_login: bool,
    pub oidc: Option<config::OidcCfg>,
    pub proxy: Option<ProxySettings>,
    pub cloudflare: Option<config::CloudflareAccessCfg>,
    pub cors_origins: Vec<String>,
    /// verified in place of the hash of an unknown user, so timing reveals no names
    dummy_hash: String,
    pub counts: (usize, usize, usize),
}

fn grants_of(
    datasets: &BTreeMap<String, Level>,
    server: &[ServerPerm],
    restricted: &[config::GrantCfg],
    roles: &[String],
    role_grants: &HashMap<String, Grants>,
    protections: &Option<Arc<super::Protections>>,
) -> Grants {
    let mut g = Grants {
        datasets: datasets.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        server: Vec::new(),
        restricted: restricted
            .iter()
            .map(config::GrantCfg::restricted)
            .collect(),
        roles: roles.to_vec(),
        protections: protections.clone(),
    };
    for s in server {
        if !g.server.contains(s) {
            g.server.push(*s);
        }
    }
    for r in roles {
        if let Some(rg) = role_grants.get(r) {
            g.extend(rg);
        }
    }
    g
}

fn summarize(g: &Grants) -> String {
    let mut parts: Vec<String> = g
        .datasets
        .iter()
        .map(|(k, v)| format!("{k}={}", v.as_str()))
        .collect();
    parts.extend(
        g.restricted
            .iter()
            .map(|r| format!("{}={} (limited)", r.dataset, r.level.as_str())),
    );
    parts.extend(g.server.iter().map(|s| s.as_str().to_string()));
    parts.join(", ")
}

impl Policy {
    /// The grants and protections whose dataset pattern covers one of datasets `old`
    /// and `new` but not the other: a rename from `old` to `new` changes who they let
    /// reach the dataset, or what they hide. A pattern that covers both names, such as
    /// `*`, applies the same way after the rename and is not listed.
    pub fn dataset_grants_changing(&self, old: &str, new: &str) -> Vec<String> {
        let changes = |pattern: &str| super::glob(pattern, old) != super::glob(pattern, new);
        let mut out = Vec::new();
        let mut look = |who: String, g: &Grants| {
            for pattern in g
                .datasets
                .iter()
                .map(|(p, _)| p)
                .chain(g.restricted.iter().map(|r| &r.dataset))
            {
                if changes(pattern) {
                    out.push(format!("{who}: dataset grant {pattern}"));
                }
            }
        };
        look("anonymous".into(), &self.anonymous);
        for (name, user) in &self.users {
            look(format!("user {name}"), &user.grants);
        }
        for (name, grants) in &self.roles {
            look(format!("role {name}"), grants);
        }
        for token in self.static_tokens.values() {
            look(format!("token {}", token.id), &token.grants);
        }
        if let Some(ps) = &self.protections {
            for (pattern, _) in &ps.list {
                if changes(pattern) {
                    out.push(format!("protection of {pattern}"));
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The grants whose branch patterns cover one of branches `old` and `new` of
    /// dataset `ds` but not the other, as `who: dataset branches` lines: a rename from
    /// `old` to `new` changes who they let reach the branch.
    pub fn branch_grants_changing(&self, ds: &str, old: &str, new: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut look = |who: String, g: &Grants| {
            for r in &g.restricted {
                if let Some(bs) = &r.branches
                    && super::glob(&r.dataset, ds)
                {
                    let a = bs.iter().any(|p| super::glob(p, old));
                    let b = bs.iter().any(|p| super::glob(p, new));
                    if a != b {
                        out.push(format!(
                            "{who}: the grant on {} for branches {}",
                            r.dataset,
                            bs.join(", ")
                        ));
                    }
                }
            }
        };
        look("anonymous".into(), &self.anonymous);
        for (n, u) in &self.users {
            look(format!("user {n}"), &u.grants);
        }
        for (n, g) in &self.roles {
            look(format!("role {n}"), g);
        }
        for t in self.static_tokens.values() {
            look(format!("token {}", t.id), &t.grants);
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn build(cfg: &FileConfig) -> Result<Policy> {
        let protections = (!cfg.protections.is_empty()).then(|| {
            Arc::new(super::Protections {
                list: cfg
                    .protections
                    .iter()
                    .map(|p| (p.dataset.clone(), Arc::new(p.protection())))
                    .collect(),
                limits: sparkles::access::Limits {
                    max_hidden: cfg.protection_limits.max_hidden_quads,
                    max_pattern_rows: cfg.protection_limits.max_pattern_rows,
                },
            })
        });
        let roles: HashMap<String, Grants> = cfg
            .roles
            .iter()
            .map(|(n, r)| {
                (
                    n.clone(),
                    grants_of(
                        &r.datasets,
                        &r.server,
                        &r.grants,
                        &[],
                        &HashMap::new(),
                        &protections,
                    ),
                )
            })
            .collect();
        let anonymous = grants_of(
            &cfg.anonymous.datasets,
            &cfg.anonymous.server,
            &cfg.anonymous.grants,
            &[],
            &roles,
            &protections,
        );
        let mut users = HashMap::new();
        for u in &cfg.users {
            users.insert(
                u.name.clone(),
                UserEntry {
                    password: u.password.clone(),
                    grants: grants_of(
                        &u.datasets,
                        &u.server,
                        &u.grants,
                        &u.roles,
                        &roles,
                        &protections,
                    ),
                    email: u.email.clone(),
                },
            );
        }
        let mut static_tokens = HashMap::new();
        let mut static_list = Vec::new();
        for t in &cfg.tokens {
            let grants = grants_of(
                &t.datasets,
                &t.server,
                &t.grants,
                &t.roles,
                &roles,
                &protections,
            );
            let digest = config::parse_token_hash(&t.hash).context("token hash")?;
            let expires = t
                .expires
                .as_deref()
                .map(config::parse_rfc3339)
                .transpose()?;
            let id = format!("cfg-{}", t.name);
            static_list.push((id.clone(), t.name.clone(), expires, summarize(&grants)));
            static_tokens.insert(
                digest,
                StaticToken {
                    id,
                    expires,
                    grants,
                },
            );
        }
        let e = &cfg.external;
        let external = External {
            allowed_users: e.allowed_users.iter().cloned().collect(),
            allowed_groups: e.allowed_groups.iter().cloned().collect(),
            default_roles: e.default_roles.clone(),
            group_roles: e.group_roles.clone(),
            user_roles: e.user_roles.clone(),
        };
        // the dummy uses the parameters of a configured password, so an unknown name
        // costs as much as a known one
        let (m, t, p) = cfg
            .users
            .iter()
            .find_map(|u| config::argon2id_params(&u.password))
            .unwrap_or((config::OWASP_M, config::OWASP_T, config::OWASP_P));
        let dummy_hash = hash_password_with(&crypto::random_token(24), m, t, p)?;
        Ok(Policy {
            realm: cfg.realm.clone(),
            public_url: cfg
                .server
                .public_url
                .as_ref()
                .map(|u| u.trim_end_matches('/').to_string()),
            anonymous,
            users,
            static_tokens,
            static_list,
            roles,
            protections,
            external,
            default_ttl: config::parse_duration(&cfg.tokens_policy.default_ttl)?,
            max_ttl: config::parse_duration(&cfg.tokens_policy.max_ttl)?,
            max_tokens_per_owner: cfg.tokens_policy.max_active_per_owner,
            mint_rate: config::parse_mint_rate(&cfg.tokens_policy.mint_rate)?,
            session_ttl: config::parse_duration(&cfg.session.ttl)?,
            session_idle: cfg
                .session
                .idle_timeout
                .as_deref()
                .map(config::parse_duration)
                .transpose()?,
            token_login: cfg.session.token_login,
            oidc: cfg.oidc.clone(),
            proxy: cfg.proxy.as_ref().map(ProxySettings::from_config),
            cloudflare: cfg.cloudflare_access.clone(),
            cors_origins: cfg.cors.origins.clone(),
            dummy_hash,
            counts: (cfg.users.len(), cfg.tokens.len(), cfg.roles.len()),
        })
    }

    pub fn has_users(&self) -> bool {
        !self.users.is_empty()
    }

    /// Admission of an OIDC or proxy identity: with both lists empty everyone is
    /// admitted; otherwise the name or one of the groups must be listed.
    pub fn admitted(&self, name: &str, groups: &[String]) -> bool {
        let x = &self.external;
        (x.allowed_users.is_empty() && x.allowed_groups.is_empty())
            || x.allowed_users.contains(name)
            || groups.iter().any(|g| x.allowed_groups.contains(g))
    }

    /// The mail address an administrator set for configured user `name`.
    pub fn user_email(&self, name: &str) -> Option<&str> {
        self.users.get(name).and_then(|u| u.email.as_deref())
    }

    /// The grants of an identity under this policy; `None` when it no longer exists or
    /// is no longer admitted.
    pub fn identity_grants(&self, who: &Identity) -> Option<Grants> {
        match who.kind {
            Kind::User => self.users.get(&who.name).map(|u| u.grants.clone()),
            Kind::Oidc | Kind::Proxy => {
                if !self.admitted(&who.name, &who.groups) {
                    return None;
                }
                let x = &self.external;
                let mut roles: Vec<&String> = x.default_roles.iter().collect();
                for g in &who.groups {
                    roles.extend(x.group_roles.get(g).into_iter().flatten());
                }
                roles.extend(x.user_roles.get(&who.name).into_iter().flatten());
                let mut grants = Grants {
                    protections: self.protections.clone(),
                    ..Default::default()
                };
                for r in roles {
                    if !grants.roles.contains(r) {
                        grants.roles.push(r.clone());
                    }
                    if let Some(rg) = self.roles.get(r) {
                        grants.extend(rg);
                    }
                }
                Some(grants)
            }
            _ => None,
        }
    }
}

/// An argon2id PHC string for `password` with explicit parameters.
pub fn hash_password_with(password: &str, m: u32, t: u32, p: u32) -> Result<String> {
    use argon2::password_hash::PasswordHasher;
    let params = argon2::Params::new(m, t, p, None).map_err(|e| anyhow::anyhow!("{e}"))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    Ok(a.hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

/// An argon2id PHC string with the OWASP parameters (`sparkles auth hash`).
pub fn hash_password(password: &str) -> Result<String> {
    hash_password_with(password, config::OWASP_M, config::OWASP_T, config::OWASP_P)
}

fn verify_password(password: &[u8], phc: &str) -> bool {
    use argon2::password_hash::PasswordVerifier;
    argon2::Argon2::default()
        .verify_password(password, phc)
        .is_ok()
}

/// A well-formed token: `spk_` + 43 base64url characters.
pub fn well_formed_token(t: &str) -> bool {
    t.len() == 47
        && t.starts_with("spk_")
        && t[4..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A new random token (`spk_` + 43 base64url characters of 32 random bytes).
pub fn new_token() -> String {
    format!("spk_{}", crypto::random_token(32))
}

/// `sha256:<hex>` of a token string.
pub fn token_hash(token: &str) -> String {
    format!("sha256:{}", crypto::sha256_hex(token.as_bytes()))
}

/// How many times one request authenticates when authority changes overlap it,
/// before it is refused with a retryable status.
pub const AUTH_ATTEMPTS: u32 = 3;

/// The password verifications one request may still run, shared by the auth
/// middleware and the login handler through a request extension. One request runs
/// at most [`AUTH_ATTEMPTS`] verifications for its single charge to the address,
/// however its `Authorization` header and its login body divide them. A request
/// past the budget gets [`Failure::Changed`], since only overlapping authority
/// changes make a request verify more than twice.
#[derive(Clone, Default)]
pub struct VerifyBudget(Arc<AtomicU32>);

impl VerifyBudget {
    /// Spend one verification; `false` when none is left.
    pub fn take(&self) -> bool {
        self.0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < AUTH_ATTEMPTS).then_some(n + 1)
            })
            .is_ok()
    }
}

/// The pause before authentication attempt `attempt` (from 1), which lets an
/// exclusive authority update finish.
pub async fn authority_backoff(attempt: u32) {
    tokio::time::sleep(Duration::from_millis(2 << attempt)).await;
}

/// Why authentication failed (metric label `reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Malformed,
    Invalid,
    Expired,
    Busy,
    State,
    Idp,
    NotAllowed,
    /// not checked: the client address has no authentication failures left
    Limited,
    /// not decided: an authority change kept overlapping the authentication, so the
    /// request is refused for retry without counting as a failed credential
    Changed,
}

impl Failure {
    pub const ALL: [Failure; 9] = [
        Failure::Malformed,
        Failure::Invalid,
        Failure::Expired,
        Failure::Busy,
        Failure::State,
        Failure::Idp,
        Failure::NotAllowed,
        Failure::Limited,
        Failure::Changed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Failure::Malformed => "malformed",
            Failure::Invalid => "invalid",
            Failure::Expired => "expired",
            Failure::Busy => "busy",
            Failure::State => "state",
            Failure::Idp => "idp",
            Failure::NotAllowed => "not_allowed",
            Failure::Limited => "limited",
            Failure::Changed => "changed",
        }
    }
}

/// Metric label `scheme` of failures.
pub const FAILURE_SCHEMES: [&str; 5] = ["basic", "bearer", "session", "oidc", "proxy"];

/// A failed authentication: the scheme tried (`FAILURE_SCHEMES`) and why it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthError {
    pub scheme: &'static str,
    pub failure: Failure,
}

/// The result of authenticating a request.
pub struct Authenticated {
    pub principal: Principal,
    /// the request carried an invalid session cookie: the response clears it
    pub clear_cookie: bool,
}

/// Counters of the auth layer (closed label sets; no principal label).
#[derive(Default)]
pub struct AuthMetrics {
    /// `[scheme][reason]` (`FAILURE_SCHEMES` × `Failure::ALL`)
    pub failures: [[AtomicU64; 9]; 5],
    /// `routes::Denied::ALL`
    pub denied: [AtomicU64; 6],
    /// `[method][result]`: oidc, password, token × ok, denied, error
    pub logins: [[AtomicU64; 3]; 3],
    /// api, ui, cli-loopback, cli-device
    pub minted: [AtomicU64; 4],
    pub revoked: AtomicU64,
    pub password_verifications: AtomicU64,
    pub untrusted_proxy_headers: AtomicU64,
    /// ok, error
    pub reloads: [AtomicU64; 2],
}

pub const MINT_VIA: [&str; 4] = ["api", "ui", "cli-loopback", "cli-device"];

/// Verified Basic credentials and verifications in progress, keyed by
/// `HMAC(k, user ‖ 0 ‖ password)`; one lock, so a request never misses both.
#[derive(Default)]
struct Creds {
    cache: HashMap<[u8; 32], (Principal, Instant)>,
    inflight: HashMap<[u8; 32], Inflight>,
}

/// A password verification in progress, shared by concurrent requests.
type Inflight = Arc<tokio::sync::OnceCell<Option<Principal>>>;

/// The permits of argon2 verifications and the bounded queue for them.
struct Argon {
    permits: tokio::sync::Semaphore,
    size: usize,
    waiting: AtomicUsize,
    /// verifications running and waiting, per client network
    clients: Mutex<HashMap<ClientKey, usize>>,
    per_client: usize,
}

/// A client network's place among the password verifications, left when dropped.
struct ClientSlot<'a> {
    clients: &'a Mutex<HashMap<ClientKey, usize>>,
    key: ClientKey,
}

impl<'a> ClientSlot<'a> {
    fn enter(
        clients: &'a Mutex<HashMap<ClientKey, usize>>,
        key: &ClientKey,
        max: usize,
    ) -> Option<ClientSlot<'a>> {
        let mut m = clients.lock();
        let n = m.entry(key.clone()).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(ClientSlot {
            clients,
            key: key.clone(),
        })
    }
}

impl Drop for ClientSlot<'_> {
    fn drop(&mut self) {
        let mut m = self.clients.lock();
        if let Some(n) = m.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.key);
            }
        }
    }
}

/// A place in the queue of password verifications, left when dropped (also when the
/// request is cancelled).
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn enter(n: &'a AtomicUsize, max: usize) -> Option<Waiting<'a>> {
        n.try_update(Ordering::Relaxed, Ordering::Relaxed, |w| {
            (w < max).then_some(w + 1)
        })
        .ok()
        .map(|_| Waiting(n))
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A password login verified under one stable authority generation.
pub struct VerifiedLogin {
    /// the verified user (the login handler needs only its name, which it sent)
    #[cfg_attr(not(test), allow(dead_code))]
    pub principal: Principal,
    /// the generation the verification began and ended in
    pub generation: u64,
    /// the policy of that generation
    pub policy: Arc<Policy>,
}

/// A test interleaving run inside authentication.
#[cfg(any(test, feature = "test-hooks"))]
pub type TestHook = Box<dyn FnMut(&Auth) + Send>;

/// Points inside authentication where tests interleave other work.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Default)]
pub struct TestHooks {
    /// after a stored token or session record was copied, before it is used
    pub after_lookup: Option<TestHook>,
    /// after a password verification finished
    pub after_verify: Option<TestHook>,
    /// after a login created its session, before the session is answered
    pub after_issue: Option<TestHook>,
    /// after an OIDC callback's provider exchange and policy checks, before its
    /// session is created
    pub before_issue: Option<TestHook>,
    /// when a change feed or long poll starts waiting for a commit
    pub waiting: Option<TestHook>,
    /// when a live query starts coalescing events
    pub coalescing: Option<TestHook>,
    /// when a co-editing stream has an event to send, before it checks access again
    pub coedit_emit: Option<TestHook>,
}

/// The auth state of a server: the current policy, the token and session stores, the
/// login flows in progress and the password machinery.
pub struct Auth {
    path: Option<PathBuf>,
    /// One registry shared by policy and credential stores. Its atomic generation
    /// invalidates prepared reads and asynchronous authentication lookups.
    authority: Arc<sparkles::access::authority::AuthorityRegistry>,
    policy: ArcSwap<Policy>,
    creds: Mutex<Creds>,
    argon: Argon,
    /// the auth layer's own limits ([`MINT`], [`DEVICE`], [`DEVICE_CODE`]) on the
    /// server's rate-limit machinery
    pub throttle: crate::ratelimit::RateLimiter,
    hmac_key: Vec<u8>,
    pub tokens: TokenStore,
    pub sessions: SessionStore,
    pub keys: Keys,
    pub oidc: super::oidc::OidcState,
    /// the Cloudflare Access verifier of the current policy, and the settings it was
    /// built from
    cloudflare: parking_lot::RwLock<Option<(String, Arc<CloudflareAccess>)>>,
    /// the groups last recorded for each OIDC or proxy owner, so that an unchanged list
    /// costs no store lookup (bounded; cleared when full)
    refreshed: Mutex<HashMap<String, Vec<String>>>,
    /// told each time a provider or proxy vouches for an OIDC or proxy identity, so
    /// that watches on entities follow its groups and verified address (spec U12)
    vouched: parking_lot::RwLock<Option<VouchedHook>>,
    pub cli: super::grants::CliGrants,
    pub metrics: AuthMetrics,
    /// seconds added to the clock (tests)
    clock_offset: AtomicI64,
    /// The fixed wall-clock sample for tests that advance time explicitly.
    #[cfg(any(test, feature = "test-hooks"))]
    frozen_clock: std::sync::OnceLock<i64>,
    untrusted_warned: Mutex<Option<Instant>>,
    /// interleavings that tests run inside authentication
    #[cfg(any(test, feature = "test-hooks"))]
    pub hooks: Mutex<TestHooks>,
}

impl Auth {
    /// Load and validate `path`, and open the stores under `<data>/auth/`; returns the
    /// warnings to log.
    pub fn open(path: &Path, data_dir: &Path) -> Result<(Auth, Vec<String>)> {
        let (cfg, warnings) = FileConfig::load(path)?;
        let mut auth = Auth::from_config(&cfg, data_dir)?;
        auth.path = Some(path.to_path_buf());
        Ok((auth, warnings))
    }

    pub fn from_config(cfg: &FileConfig, data_dir: &Path) -> Result<Auth> {
        let dir = data_dir.join("auth");
        store::private_dir(&dir)?;
        let key_file = cfg
            .session
            .key_file
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.join("session.key"));
        let permits = std::thread::available_parallelism()
            .map_or(1, |n| n.get() / 2)
            .max(1);
        let policy = Policy::build(cfg)?;
        let now = store::unix_now();
        let oidc = super::oidc::OidcState::new(&policy)?;
        let throttle = crate::ratelimit::RateLimiter::new(&throttle_config(&policy))
            .map_err(anyhow::Error::msg)?;
        let cloudflare = parking_lot::RwLock::new(None);
        rebuild_cloudflare(&cloudflare, &policy)?;
        let authority = Arc::new(sparkles::access::authority::AuthorityRegistry::default());
        Ok(Auth {
            authority: authority.clone(),
            path: None,
            policy: ArcSwap::from_pointee(policy),
            creds: Mutex::new(Creds::default()),
            argon: Argon {
                permits: tokio::sync::Semaphore::new(permits),
                size: permits,
                waiting: AtomicUsize::new(0),
                clients: Mutex::new(HashMap::new()),
                per_client: permits.max(MIN_PER_CLIENT),
            },
            throttle,
            hmac_key: crypto::random_bytes(32),
            tokens: TokenStore::open_with_registry(dir.join("tokens.json"), authority.clone())?,
            sessions: SessionStore::open_with_registry(dir.join("sessions.json"), now, authority)?,
            keys: Keys::load_or_create(&key_file)?,
            oidc,
            cloudflare,
            refreshed: Mutex::new(HashMap::new()),
            vouched: parking_lot::RwLock::new(None),
            cli: super::grants::CliGrants::open(dir.join("device-grants.json"), now)?,
            metrics: AuthMetrics::default(),
            clock_offset: AtomicI64::new(0),
            #[cfg(any(test, feature = "test-hooks"))]
            frozen_clock: std::sync::OnceLock::new(),
            untrusted_warned: Mutex::new(None),
            #[cfg(any(test, feature = "test-hooks"))]
            hooks: Mutex::new(TestHooks::default()),
        })
    }

    pub fn policy(&self) -> Arc<Policy> {
        self.policy.load_full()
    }

    /// Tell `f` each time a provider or proxy vouches for an OIDC or proxy identity:
    /// the identity, whether the groups were asserted, and what was said of its
    /// address.
    pub fn on_vouched(&self, f: VouchedHook) {
        *self.vouched.write() = Some(f);
    }

    /// A provider or proxy vouched for `who` now; `groups` says whether it asserted the
    /// groups, which an absent claim or header does not.
    pub fn vouched(&self, who: &Identity, groups: bool, email: &super::EmailClaim) {
        let f = self.vouched.read().clone();
        if let Some(f) = f {
            f(who, groups, email);
        }
    }

    /// Unix seconds (with the test clock offset).
    pub fn now(&self) -> i64 {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(&now) = self.frozen_clock.get() {
            return now + self.clock_offset.load(Ordering::Relaxed);
        }
        store::unix_now() + self.clock_offset.load(Ordering::Relaxed)
    }

    /// Password verifications running and waiting for a permit.
    pub fn argon_load(&self) -> (usize, usize) {
        let a = &self.argon;
        (
            a.size.saturating_sub(a.permits.available_permits()),
            a.waiting.load(Ordering::Relaxed),
        )
    }

    /// Take every verification permit (tests: verifications queue until it is dropped).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn hold_verifications(&self) -> tokio::sync::SemaphorePermit<'_> {
        let a = &self.argon;
        a.permits.try_acquire_many(a.size as u32).unwrap()
    }

    /// Hold an authority update open (tests: every authentication observes a change
    /// in progress until it is dropped).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn hold_authority_update(&self) -> sparkles::access::authority::AuthorityUpdate<'_> {
        self.authority.begin_update()
    }

    /// Run a test hook, outside the hooks' own lock.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn run_hook(&self, pick: fn(&mut TestHooks) -> &mut Option<TestHook>) {
        let taken = pick(&mut self.hooks.lock()).take();
        if let Some(mut hook) = taken {
            hook(self);
            let mut hooks = self.hooks.lock();
            let slot = pick(&mut hooks);
            if slot.is_none() {
                *slot = Some(hook);
            }
        }
    }

    /// Password verifications that may wait for a permit.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn verification_queue(&self) -> (usize, usize) {
        (self.argon.size, self.argon.size * QUEUE_PER_PERMIT)
    }

    /// Password verifications one client network may have running and waiting.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn verifications_per_client(&self) -> usize {
        self.argon.per_client
    }

    /// Freeze the wall-clock sample so only explicit advances move the clock (tests).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn freeze_clock(&self) {
        self.frozen_clock.get_or_init(store::unix_now);
    }

    /// Move the clock forward (tests).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn advance(&self, secs: i64) {
        self.clock_offset.fetch_add(secs, Ordering::Relaxed);
    }

    /// Re-read the configuration file. On error the old policy stays.
    pub fn reload(&self) -> Result<Vec<String>> {
        let r = (|| {
            let path = self
                .path
                .as_ref()
                .context("no configuration file to reload")?;
            let (cfg, warnings) = FileConfig::load(path)?;
            let p = Policy::build(&cfg)?;
            let _update = self.authority.begin_update();
            self.oidc.reconfigure(&p)?;
            rebuild_cloudflare(&self.cloudflare, &p)?;
            // the throttle keeps its clients' state
            self.throttle
                .reload(&throttle_config(&p))
                .map_err(anyhow::Error::msg)?;
            self.policy.store(Arc::new(p));
            self.creds.lock().cache.clear();
            Ok(warnings)
        })();
        self.metrics.reloads[usize::from(r.is_err())].fetch_add(1, Ordering::Relaxed);
        if r.is_ok() {
            tracing::info!(target: "sparkles::audit", event = "auth_reloaded");
        }
        r
    }

    pub fn count_failure(&self, e: AuthError) {
        let s = FAILURE_SCHEMES
            .iter()
            .position(|x| *x == e.scheme)
            .unwrap_or(1);
        let r = Failure::ALL
            .iter()
            .position(|f| *f == e.failure)
            .unwrap_or(0);
        self.metrics.failures[s][r].fetch_add(1, Ordering::Relaxed);
    }

    pub fn count_login(&self, method: Method, result: &str) {
        let m = match method {
            Method::Oidc => 0,
            Method::Password => 1,
            Method::Token => 2,
        };
        let r = match result {
            "ok" => 0,
            "denied" => 1,
            _ => 2,
        };
        self.metrics.logins[m][r].fetch_add(1, Ordering::Relaxed);
    }

    /// Cookie attributes for this request: `Secure` and `__Host-` when the public URL,
    /// or else the proxy's `X-Forwarded-Proto`, says https.
    pub fn cookie_mode(&self, h: &HeaderMap) -> CookieMode {
        let secure = match &self.policy.load().public_url {
            Some(u) => u.starts_with("https://"),
            None => h
                .get("x-forwarded-proto")
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"https")),
        };
        CookieMode { secure }
    }

    /// The registry of authority generations shared by the policy and the credential
    /// stores. A typed write holds its shared fence across its authority check and its
    /// publication ([`AuthorityRegistry::begin_hold`]), so that a policy change or the
    /// revocation of its credential is ordered before the check or after the commit.
    ///
    /// [`AuthorityRegistry::begin_hold`]: sparkles::access::authority::AuthorityRegistry::begin_hold
    pub fn authority_registry(&self) -> &Arc<sparkles::access::authority::AuthorityRegistry> {
        &self.authority
    }

    /// The nonblocking authority generation. Odd values mean a visible rights
    /// mutation is in progress. Lookup callers require one unchanged even value.
    pub fn epoch(&self) -> u64 {
        self.authority.generation()
    }

    /// Whether the credential a principal was authenticated with has reached the
    /// expiry recorded at authentication: a token's or provider assertion's end, or
    /// a session's absolute lifetime or idle timeout, whichever came first. An open
    /// stream does not renew a session.
    pub fn credential_expired(&self, p: &Principal) -> bool {
        p.info.expires.is_some_and(|e| self.now() >= e)
    }

    /// Whether the stored credential a principal was authenticated with is still
    /// stored. Logout, back-channel logout, eviction, pruning and token revocation
    /// remove one credential each without moving the global generation, so a
    /// long-lived read bound to that credential checks this as well.
    pub fn credential_live(&self, p: &Principal) -> bool {
        if let Some(digest) = &p.info.session
            && !self.sessions.contains(digest)
        {
            return false;
        }
        if !p.info.static_token
            && let Some(id) = p.info.token_id.as_deref()
            && !self.tokens.contains(id)
        {
            return false;
        }
        true
    }

    /// The configured user `name` as a principal, without a credential, for work the
    /// server does as that user, such as reading a GraphRAG build's projection as its
    /// `principal` (spec C22 §6), or re-checking a vocabulary approver's roles (spec
    /// U12). `None` when the policy has no such user.
    pub fn user_principal(&self, name: &str) -> Option<Principal> {
        let policy = self.policy.load_full();
        let u = policy.users.get(name)?;
        Some(
            Principal::new(Kind::User, name, Scheme::None, Access::of(u.grants.clone())).with_info(
                PrincipalInfo {
                    owner: Some(Identity {
                        kind: Kind::User,
                        name: name.to_string(),
                        groups: Vec::new(),
                        display_name: None,
                    }),
                    ..Default::default()
                },
            ),
        )
    }

    /// A configured token by its public identifier for authorization of durable
    /// effects performed on its behalf. This does not authenticate a request.
    pub fn configured_token_principal(&self, id: &str) -> Option<Principal> {
        let policy = self.policy.load();
        let token = policy.static_tokens.values().find(|token| token.id == id)?;
        if token.expires.is_some_and(|expires| expires <= self.now()) {
            return None;
        }
        Some(Principal::new(
            Kind::Token,
            id,
            Scheme::None,
            Access::of(token.grants.clone()),
        ))
    }

    /// The anonymous principal of the current policy.
    pub fn anonymous_principal(&self) -> Principal {
        self.anonymous(&self.policy.load())
    }

    fn anonymous(&self, policy: &Policy) -> Principal {
        Principal::new(
            Kind::Anonymous,
            "anonymous",
            Scheme::None,
            Access::of(policy.anonymous.clone()),
        )
    }

    /// The first applicable source wins: `Authorization`, the session cookie, trusted
    /// proxy headers, anonymous. Invalid `Authorization` is an error, never anonymous;
    /// an invalid session cookie is ignored (and cleared).
    ///
    /// `admission`: the request's standing under the pre-authentication limit, charged
    /// before a password is verified; `client`: the network of the client, whose
    /// password verifications are capped; `resource`: the identifier of `/$/mcp` when
    /// the request goes there and the endpoint is an OAuth protected resource, which
    /// OIDC access tokens may then name as their audience.
    pub async fn authenticate(
        &self,
        h: &HeaderMap,
        peer: Option<&Peer>,
        admission: Option<&Admission>,
        client: Option<&ClientKey>,
        resource: Option<&str>,
        budget: Option<&VerifyBudget>,
    ) -> Result<Authenticated, AuthError> {
        let policy = self.policy.load_full();
        let ok = |principal| Authenticated {
            principal,
            clear_cookie: false,
        };
        if let Some(v) = h.get(header::AUTHORIZATION) {
            return self
                .authorization(&policy, v, admission, client, resource, budget)
                .await
                .map(ok);
        }
        let mut clear_cookie = false;
        let mode = self.cookie_mode(h);
        if let Some(c) = super::session::cookie(h, &mode.name(super::SESSION_COOKIE)) {
            match self.session_principal(&policy, c) {
                Some(p) => return Ok(ok(p)),
                None => clear_cookie = true,
            }
        }
        // Cloudflare Access's signed assertion: honored from any peer, since its
        // signature is checked; an invalid one is refused like a bad Authorization
        if let Some(v) = h.get(jwt::CF_ASSERTION)
            && let Some(cf) = self.cloudflare_client()
        {
            return self
                .cloudflare_principal(&policy, &cf, v)
                .await
                .map(|principal| Authenticated {
                    principal,
                    clear_cookie,
                });
        }
        if let Some(px) = &policy.proxy
            && px.has_headers(h)
        {
            if px.trusted.trusts(peer) {
                if let Some((name, groups)) = px.identity(h) {
                    // a request without the groups header asserts no groups
                    let asserted = px
                        .groups_header
                        .as_ref()
                        .is_some_and(|g| h.contains_key(g.as_str()));
                    let who = Identity {
                        kind: Kind::Proxy,
                        name: name.clone(),
                        groups: groups.clone(),
                        display_name: None,
                    };
                    if asserted {
                        self.refresh_owner(&who);
                    }
                    // a proxy without a groups header never passes groups
                    self.vouched(
                        &who,
                        asserted || px.groups_header.is_none(),
                        &px.verified_email(h),
                    );
                    return match self.proxy_principal(&policy, &name, groups) {
                        Some(p) => Ok(Authenticated {
                            principal: p,
                            clear_cookie,
                        }),
                        None => Err(AuthError {
                            scheme: "proxy",
                            failure: Failure::NotAllowed,
                        }),
                    };
                }
            } else {
                self.metrics
                    .untrusted_proxy_headers
                    .fetch_add(1, Ordering::Relaxed);
                let mut last = self.untrusted_warned.lock();
                if last.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
                    *last = Some(Instant::now());
                    let from = match peer {
                        Some(Peer::Tcp(a) | Peer::Tls(a, _)) => a.ip().to_string(),
                        Some(Peer::Unix) => "the Unix socket".into(),
                        None => "an unknown peer".into(),
                    };
                    tracing::warn!(target: "sparkles::auth::policy", "ignored proxy identity headers from untrusted {from}");
                }
            }
        }
        Ok(Authenticated {
            principal: self.anonymous(&policy),
            clear_cookie,
        })
    }

    async fn authorization(
        &self,
        policy: &Policy,
        v: &axum::http::HeaderValue,
        admission: Option<&Admission>,
        client: Option<&ClientKey>,
        resource: Option<&str>,
        budget: Option<&VerifyBudget>,
    ) -> Result<Principal, AuthError> {
        let malformed = |scheme| AuthError {
            scheme,
            failure: Failure::Malformed,
        };
        let v = v.to_str().map_err(|_| malformed("bearer"))?;
        let (scheme, rest) = v.trim().split_once(' ').unwrap_or((v.trim(), ""));
        let rest = rest.trim();
        if scheme.eq_ignore_ascii_case("bearer") {
            if rest.is_empty() {
                return Err(malformed("bearer"));
            }
            // an access token of the OIDC provider (a JWT), else a Sparkles token
            if !rest.starts_with("spk_")
                && jwt::looks_like_jwt(rest)
                && let Some(oidc) = self.oidc.client()
                && (oidc.accepts_access_tokens() || resource.is_some())
            {
                return self
                    .access_token_principal(policy, &oidc, rest, resource)
                    .await;
            }
            return self.token_principal(policy, rest, Scheme::Bearer);
        }
        if !scheme.eq_ignore_ascii_case("basic") {
            return Err(malformed("bearer"));
        }
        let decoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(rest)
                .map_err(|_| malformed("basic"))?,
        );
        let text = std::str::from_utf8(&decoded).map_err(|_| malformed("basic"))?;
        let (user, password) = text.split_once(':').ok_or(malformed("basic"))?;
        if password.starts_with("spk_") {
            // Basic-only clients carry a token as the password; the user is ignored
            return self.token_principal(policy, password, Scheme::Basic);
        }
        self.password(policy, user, password, admission, client, budget)
            .await
    }

    /// A static or minted token.
    pub fn token_principal(
        &self,
        policy: &Policy,
        token: &str,
        scheme: Scheme,
    ) -> Result<Principal, AuthError> {
        let err = |failure| AuthError {
            scheme: if scheme == Scheme::Basic {
                "basic"
            } else {
                "bearer"
            },
            failure,
        };
        if !well_formed_token(token) {
            return Err(err(Failure::Invalid));
        }
        let digest = crypto::sha256(token.as_bytes());
        let now = self.now();
        if let Some(t) = policy.static_tokens.get(&digest) {
            if t.expires.is_some_and(|x| x <= now) {
                return Err(err(Failure::Expired));
            }
            return Ok(
                Principal::new(Kind::Token, &t.id, scheme, Access::of(t.grants.clone())).with_info(
                    PrincipalInfo {
                        token_id: Some(t.id.clone()),
                        static_token: true,
                        expires: t.expires,
                        ..Default::default()
                    },
                ),
            );
        }
        let rec = self
            .tokens
            .by_digest(&digest)
            .ok_or(err(Failure::Invalid))?;
        #[cfg(any(test, feature = "test-hooks"))]
        self.run_hook(|h| &mut h.after_lookup);
        if rec.expires_at() <= now {
            return Err(err(Failure::Expired));
        }
        let access = self
            .token_access(policy, &rec, now, 0)
            .ok_or(err(Failure::Invalid))?;
        self.tokens.touch(&rec.id, now);
        Ok(minted(rec, scheme, access))
    }

    /// Effective permissions of a minted token: its scope ∩ its parent's (a chain), or
    /// ∩ its owner's grants under the current policy. `None`: no longer valid.
    pub fn token_access(
        &self,
        policy: &Policy,
        rec: &TokenRecord,
        now: i64,
        depth: usize,
    ) -> Option<Access> {
        if depth >= super::tokens::MAX_CHAIN || rec.expires_at() <= now {
            return None;
        }
        let mut access = match &rec.parent {
            Some(pid) => {
                let parent = self.tokens.get(pid)?;
                self.token_access(policy, &parent, now, depth + 1)?
            }
            None => Access::of(policy.identity_grants(&rec.owner)?),
        };
        access.scopes.push(rec.scope.clone());
        Some(access)
    }

    fn proxy_principal(
        &self,
        policy: &Policy,
        name: &str,
        groups: Vec<String>,
    ) -> Option<Principal> {
        let who = Identity {
            kind: Kind::Proxy,
            name: name.to_string(),
            groups,
            display_name: None,
        };
        let grants = policy.identity_grants(&who)?;
        let csrf = self.keys.csrf(&format!("proxy:{name}"));
        Some(
            Principal::new(Kind::Proxy, name, Scheme::Proxy, Access::of(grants)).with_info(
                PrincipalInfo {
                    owner: Some(who),
                    csrf: Some(csrf),
                    ..Default::default()
                },
            ),
        )
    }

    /// The Cloudflare Access verifier of the current policy.
    fn cloudflare_client(&self) -> Option<Arc<CloudflareAccess>> {
        self.cloudflare.read().as_ref().map(|(_, c)| c.clone())
    }

    /// Record `who`'s current groups in the tokens and sessions it owns (open question
    /// 10 of the spec: token permissions follow the provider's groups). Called whenever
    /// the provider or proxy asserts the groups, admitted or not, so that an identity
    /// removed from a group loses what its tokens got through it.
    pub fn refresh_owner(&self, who: &Identity) {
        let key = who.log_name();
        {
            let mut seen = self.refreshed.lock();
            if seen.get(&key) == Some(&who.groups) {
                return;
            }
            if seen.len() >= CACHE_MAX {
                seen.clear();
            }
            seen.insert(key.clone(), who.groups.clone());
        }
        let tokens = self.tokens.refresh_groups(who);
        let sessions = self.sessions.refresh_groups(who);
        match (tokens, sessions) {
            (Ok(0), Ok(0)) => {}
            (Ok(t), Ok(s)) => tracing::info!(
                target: "sparkles::audit",
                event = "groups_refreshed",
                owner = key.as_str(),
                tokens = t,
                sessions = s,
            ),
            (Err(e), _) | (_, Err(e)) => {
                // retried at the next request that asserts the groups
                self.refreshed.lock().remove(&key);
                tracing::error!(target: "sparkles::auth::policy", "cannot record the groups of {key}: {e:#}");
            }
        }
    }

    /// An access token of the OIDC provider on the API: an `oidc:` principal with the
    /// token's groups, admitted and mapped to roles like a UI login. Its `sparkles:`
    /// scopes bound its grants when it carries any, and always when only the `/$/mcp`
    /// resource accepted it (a token for the resource without such scopes gets nothing).
    async fn access_token_principal(
        &self,
        policy: &Policy,
        oidc: &super::oidc::Oidc,
        token: &str,
        resource: Option<&str>,
    ) -> Result<Principal, AuthError> {
        let err = |failure| AuthError {
            scheme: "bearer",
            failure,
        };
        let verified = match oidc.verify_access_token(token, resource).await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!(target: "sparkles::auth::policy", "access token refused: {e}");
                return Err(err(jwt_failure(&e)));
            }
        };
        let oauth = super::oauth::sparkles_scopes(&verified.scopes);
        let oauth = (!oauth.is_empty() || !verified.api).then_some(oauth);
        let claims = verified.claims;
        let Some(cfg) = &policy.oidc else {
            return Err(err(Failure::Invalid));
        };
        let Some(name) = jwt::name_claim(&claims, cfg.api_name_claim()) else {
            tracing::debug!(
                target: "sparkles::auth::policy",
                "access token refused: it has no {} claim",
                cfg.api_name_claim()
            );
            return Err(err(Failure::Invalid));
        };
        let groups_claim = claims.get(&cfg.groups_claim);
        let who = Identity {
            kind: Kind::Oidc,
            name: name.clone(),
            groups: jwt::strings(groups_claim),
            display_name: claims
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        };
        if groups_claim.is_some() {
            self.refresh_owner(&who);
        }
        self.vouched(
            &who,
            groups_claim.is_some(),
            &super::EmailClaim::of_claims(&claims),
        );
        let grants = policy
            .identity_grants(&who)
            .ok_or(err(Failure::NotAllowed))?;
        let expires = claims
            .get("exp")
            .and_then(serde_json::Value::as_f64)
            .map(|e| e as i64);
        let mut access = Access::of(grants);
        if let Some(names) = &oauth {
            access.scopes.push(super::oauth::scope_of(names));
        }
        Ok(
            Principal::new(Kind::Oidc, &name, Scheme::Bearer, access).with_info(PrincipalInfo {
                owner: Some(who),
                expires,
                idp_token: true,
                oauth_scopes: oauth,
                ..Default::default()
            }),
        )
    }

    /// A Cloudflare Access assertion: a `proxy:` principal named by the user's email
    /// (ambient, like trusted headers, so the CSRF rules apply), or by a service token's
    /// client id (not ambient: browsers do not hold service tokens).
    async fn cloudflare_principal(
        &self,
        policy: &Policy,
        cf: &CloudflareAccess,
        v: &axum::http::HeaderValue,
    ) -> Result<Principal, AuthError> {
        let err = |failure| AuthError {
            scheme: "proxy",
            failure,
        };
        let token = v.to_str().map_err(|_| err(Failure::Malformed))?;
        let claims = match cf.verify(token.trim()).await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!(target: "sparkles::auth::policy", "Cloudflare Access assertion refused: {e}");
                return Err(err(jwt_failure(&e)));
            }
        };
        let Some((name, service)) = CloudflareAccess::account(&claims) else {
            return Err(err(Failure::Invalid));
        };
        let groups_claim = cf.groups_claim.as_ref().and_then(|g| claims.get(g));
        let who = Identity {
            kind: Kind::Proxy,
            name: name.clone(),
            groups: jwt::strings(groups_claim),
            display_name: None,
        };
        if groups_claim.is_some() {
            self.refresh_owner(&who);
        }
        // without a groups claim configured, Access never passes groups
        self.vouched(
            &who,
            groups_claim.is_some() || cf.groups_claim.is_none(),
            &super::EmailClaim::Unknown,
        );
        let grants = policy
            .identity_grants(&who)
            .ok_or(err(Failure::NotAllowed))?;
        let expires = claims
            .get("exp")
            .and_then(serde_json::Value::as_f64)
            .map(|e| e as i64);
        let (scheme, csrf) = if service {
            (Scheme::Bearer, None)
        } else {
            (
                Scheme::Proxy,
                Some(self.keys.csrf(&format!("proxy:{name}"))),
            )
        };
        Ok(
            Principal::new(Kind::Proxy, &name, scheme, Access::of(grants)).with_info(
                PrincipalInfo {
                    owner: Some(who),
                    expires,
                    csrf,
                    idp_token: service,
                    ..Default::default()
                },
            ),
        )
    }

    /// The principal of a signed session cookie; `None` for a bad signature, an
    /// unknown or expired session, or an identity that lost its access.
    fn session_principal(&self, policy: &Policy, signed: &str) -> Option<Principal> {
        let raw = self.keys.verify(super::SESSION_COOKIE, signed)?;
        let digest = crypto::sha256(raw.as_bytes());
        let now = self.now();
        let s = self.sessions.get(&digest, now, policy.session_idle)?;
        #[cfg(any(test, feature = "test-hooks"))]
        self.run_hook(|h| &mut h.after_lookup);
        let mut info = PrincipalInfo {
            owner: Some(s.principal.clone()),
            expires: Some(s.ends_at(policy.session_idle)),
            csrf: Some(self.keys.csrf(raw)),
            session: Some(digest),
            ..Default::default()
        };
        let (kind, name, access) = match s.method {
            Method::Token => {
                let rec = self.tokens.get(s.token_id.as_deref()?)?;
                let access = self.token_access(policy, &rec, now, 0)?;
                info.owner = Some(rec.owner.clone());
                info.token_id = Some(rec.id.clone());
                info.expires = Some(s.ends_at(policy.session_idle).min(rec.expires_at()));
                (Kind::Token, rec.id, access)
            }
            Method::Password | Method::Oidc => (
                s.principal.kind,
                s.principal.name.clone(),
                Access::of(policy.identity_grants(&s.principal)?),
            ),
        };
        Some(Principal::new(kind, &name, Scheme::Session, access).with_info(info))
    }

    /// Basic user and password: cache, then one argon2 verification (single-flight per
    /// credential for successes; a failure always costs each request a verification).
    async fn password(
        &self,
        policy: &Policy,
        user: &str,
        password: &str,
        admission: Option<&Admission>,
        client: Option<&ClientKey>,
        budget: Option<&VerifyBudget>,
    ) -> Result<Principal, AuthError> {
        let err = |failure| AuthError {
            scheme: "basic",
            failure,
        };
        // A verification completing after a reload must not repopulate a cache or
        // single-flight slot that a new-generation request could reuse. Checking
        // the actual borrowed policy also prevents capturing a new generation for
        // a policy that authenticate() loaded before the swap.
        // An overlapping change is not a wrong password: the caller authenticates
        // again against the current state.
        let generation = self.epoch();
        let current = self.policy.load_full();
        if generation & 1 != 0
            || !std::ptr::eq(policy, current.as_ref())
            || self.epoch() != generation
        {
            return Err(err(Failure::Changed));
        }
        let mut msg = Zeroizing::new(Vec::with_capacity(user.len() + password.len() + 9));
        msg.extend_from_slice(user.as_bytes());
        msg.push(0);
        msg.extend_from_slice(password.as_bytes());
        msg.extend_from_slice(&generation.to_be_bytes());
        let key = crypto::hmac_sha256(&self.hmac_key, &msg);
        let cell = {
            let mut c = self.creds.lock();
            if let Some((p, at)) = c.cache.get(&key)
                && at.elapsed() < CACHE_TTL
            {
                return Ok(p.clone());
            }
            c.inflight.entry(key).or_default().clone()
        };
        // a verification is charged to the address as a failure before it starts
        if admission.is_some_and(|a| !a.reserve()) {
            self.creds.lock().inflight.remove(&key);
            return Err(err(Failure::Limited));
        }
        let (phc, principal) = match policy.users.get(user) {
            Some(u) => (
                u.password.clone(),
                Some(
                    Principal::new(
                        Kind::User,
                        user,
                        Scheme::Basic,
                        Access::of(u.grants.clone()),
                    )
                    .with_info(PrincipalInfo {
                        owner: Some(Identity {
                            kind: Kind::User,
                            name: user.to_string(),
                            groups: Vec::new(),
                            display_name: None,
                        }),
                        ..Default::default()
                    }),
                ),
            ),
            None => (policy.dummy_hash.clone(), None),
        };
        let pw = Zeroizing::new(password.to_string());
        let ran = std::sync::atomic::AtomicBool::new(false);
        let shared = {
            let (phc, principal, pw) = (phc.clone(), principal.clone(), pw.clone());
            cell.get_or_try_init(|| {
                ran.store(true, Ordering::Relaxed);
                async move { self.verify(pw, phc, principal, client, budget).await }
            })
            .await
            .cloned()
        };
        let result = match shared {
            Ok(Some(p)) => Some(p),
            Ok(None) if ran.load(Ordering::Relaxed) => None,
            // another request's verification failed: a failure costs each request one
            Ok(None) => self.verify(pw, phc, principal, client, budget).await?,
            Err(e) => {
                self.creds.lock().inflight.remove(&key);
                return Err(e);
            }
        };
        let mut c = self.creds.lock();
        if let Some(p) = &result {
            if c.cache.len() >= CACHE_MAX {
                c.cache.retain(|_, (_, at)| at.elapsed() < CACHE_TTL);
                if c.cache.len() >= CACHE_MAX {
                    c.cache.clear();
                }
            }
            c.cache.insert(key, (p.clone(), Instant::now()));
        }
        c.inflight.remove(&key);
        drop(c);
        result.ok_or(err(Failure::Invalid))
    }

    /// Check a password for a UI login (no cache; one verification, charged to the
    /// address as a failure before it starts).
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn check_password(
        &self,
        user: &str,
        password: &str,
        admission: Option<&Admission>,
        client: Option<&ClientKey>,
    ) -> Result<Option<Principal>, AuthError> {
        self.check_password_at(user, password, admission, client, None)
            .await
            .map(|v| v.map(|v| v.principal))
    }

    /// Check a password for a UI login once, under one stable generation. The result
    /// carries that generation and the policy it was verified against, so the session
    /// takes its lifetime from the same policy. [`Failure::Changed`] means an authority
    /// change overlapped the check: the caller owns the retries, so one request runs at
    /// most [`AUTH_ATTEMPTS`] verifications for its single charge to the address.
    pub async fn check_password_at(
        &self,
        user: &str,
        password: &str,
        admission: Option<&Admission>,
        client: Option<&ClientKey>,
        budget: Option<&VerifyBudget>,
    ) -> Result<Option<VerifiedLogin>, AuthError> {
        let changed = AuthError {
            scheme: "session",
            failure: Failure::Changed,
        };
        let generation = self.epoch();
        if generation & 1 != 0 {
            return Err(changed);
        }
        // The policy is loaded after an even generation was read. When the same
        // generation is still current after the verification, no update began in
        // between, so this is that generation's policy.
        let policy = self.policy.load_full();
        let verified = self
            .check_password_once(&policy, user, password, admission, client, budget)
            .await?;
        if self.epoch() != generation {
            return Err(changed);
        }
        Ok(verified.map(|principal| VerifiedLogin {
            principal,
            generation,
            policy,
        }))
    }

    async fn check_password_once(
        &self,
        policy: &Policy,
        user: &str,
        password: &str,
        admission: Option<&Admission>,
        client: Option<&ClientKey>,
        budget: Option<&VerifyBudget>,
    ) -> Result<Option<Principal>, AuthError> {
        // a reservation is taken once per request, so a retry costs nothing more
        if admission.is_some_and(|a| !a.reserve()) {
            return Err(AuthError {
                scheme: "session",
                failure: Failure::Limited,
            });
        }
        let (phc, principal) = match policy.users.get(user) {
            Some(u) => (
                u.password.clone(),
                Some(Principal::new(
                    Kind::User,
                    user,
                    Scheme::Session,
                    Access::of(u.grants.clone()),
                )),
            ),
            None => (policy.dummy_hash.clone(), None),
        };
        self.verify(
            Zeroizing::new(password.to_string()),
            phc,
            principal,
            client,
            budget,
        )
        .await
    }

    /// One argon2 run under a permit: `Some(principal)` when the password matches.
    async fn verify(
        &self,
        password: Zeroizing<String>,
        phc: String,
        principal: Option<Principal>,
        client: Option<&ClientKey>,
        budget: Option<&VerifyBudget>,
    ) -> Result<Option<Principal>, AuthError> {
        let busy = AuthError {
            scheme: "basic",
            failure: Failure::Busy,
        };
        if budget.is_some_and(|b| !b.take()) {
            return Err(AuthError {
                scheme: "basic",
                failure: Failure::Changed,
            });
        }
        let a = &self.argon;
        let _client = match client {
            Some(k) => Some(ClientSlot::enter(&a.clients, k, a.per_client).ok_or(busy)?),
            None => None,
        };
        let _permit = match a.permits.try_acquire() {
            Ok(p) => p,
            Err(_) => {
                let _place = Waiting::enter(&a.waiting, a.size * QUEUE_PER_PERMIT).ok_or(busy)?;
                tokio::time::timeout(PERMIT_WAIT, a.permits.acquire())
                    .await
                    .map_err(|_| busy)?
                    .map_err(|_| busy)?
            }
        };
        self.metrics
            .password_verifications
            .fetch_add(1, Ordering::Relaxed);
        let ok = tokio::task::spawn_blocking(move || verify_password(password.as_bytes(), &phc))
            .await
            .unwrap_or(false);
        #[cfg(any(test, feature = "test-hooks"))]
        self.run_hook(|h| &mut h.after_verify);
        Ok(if ok { principal } else { None })
    }

    /// The `sparkles_auth_*` metric families (Prometheus text format).
    pub fn render_metrics(&self, o: &mut String) {
        use std::fmt::Write;
        let family = |o: &mut String, name: &str, kind: &str, help: &str| {
            let _ = writeln!(o, "# HELP {name} {help}");
            let _ = writeln!(o, "# TYPE {name} {kind}");
        };
        let m = &self.metrics;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        family(
            o,
            "sparkles_auth_failures_total",
            "counter",
            "Failed authentications by scheme and reason.",
        );
        for (si, scheme) in FAILURE_SCHEMES.iter().enumerate() {
            for (ri, reason) in Failure::ALL.iter().enumerate() {
                let _ = writeln!(
                    o,
                    "sparkles_auth_failures_total{{scheme=\"{scheme}\",reason=\"{}\"}} {}",
                    reason.as_str(),
                    get(&m.failures[si][ri])
                );
            }
        }
        family(
            o,
            "sparkles_auth_denied_total",
            "counter",
            "Requests refused by the auth layer by kind.",
        );
        for (i, kind) in super::Denied::ALL.iter().enumerate() {
            let _ = writeln!(
                o,
                "sparkles_auth_denied_total{{kind=\"{}\"}} {}",
                kind.as_str(),
                get(&m.denied[i])
            );
        }
        family(
            o,
            "sparkles_auth_logins_total",
            "counter",
            "UI logins by method and result.",
        );
        for (mi, method) in ["oidc", "password", "token"].iter().enumerate() {
            for (ri, result) in ["ok", "denied", "error"].iter().enumerate() {
                let _ = writeln!(
                    o,
                    "sparkles_auth_logins_total{{method=\"{method}\",result=\"{result}\"}} {}",
                    get(&m.logins[mi][ri])
                );
            }
        }
        family(
            o,
            "sparkles_auth_tokens_minted_total",
            "counter",
            "API tokens minted by channel.",
        );
        for (i, via) in MINT_VIA.iter().enumerate() {
            let _ = writeln!(
                o,
                "sparkles_auth_tokens_minted_total{{via=\"{via}\"}} {}",
                get(&m.minted[i])
            );
        }
        let now = self.now();
        let (users, tokens, roles) = self.policy.load().counts;
        for (name, kind, help, v) in [
            (
                "sparkles_auth_tokens_revoked_total",
                "counter",
                "API tokens revoked.",
                get(&m.revoked) as usize,
            ),
            (
                "sparkles_auth_tokens_active",
                "gauge",
                "Unexpired minted API tokens.",
                self.tokens.active(now),
            ),
            (
                "sparkles_auth_sessions_active",
                "gauge",
                "Unexpired UI sessions.",
                self.sessions.active(now),
            ),
            (
                "sparkles_auth_device_grants_pending",
                "gauge",
                "Device-code logins waiting for approval.",
                self.cli.pending(now),
            ),
            (
                "sparkles_auth_password_verifications_total",
                "counter",
                "argon2 password verifications (cache hits excluded).",
                get(&m.password_verifications) as usize,
            ),
            (
                "sparkles_auth_password_verifications_running",
                "gauge",
                "argon2 password verifications running.",
                self.argon_load().0,
            ),
            (
                "sparkles_auth_password_verifications_waiting",
                "gauge",
                "Password verifications waiting for a permit (bounded; more are refused as busy).",
                self.argon_load().1,
            ),
            (
                "sparkles_auth_untrusted_proxy_headers_total",
                "counter",
                "Requests with proxy identity headers from untrusted peers (ignored).",
                get(&m.untrusted_proxy_headers) as usize,
            ),
            (
                "sparkles_auth_policy_users",
                "gauge",
                "Configured users.",
                users,
            ),
            (
                "sparkles_auth_policy_tokens",
                "gauge",
                "Configured static API tokens.",
                tokens,
            ),
            (
                "sparkles_auth_policy_roles",
                "gauge",
                "Configured roles.",
                roles,
            ),
        ] {
            family(o, name, kind, help);
            let _ = writeln!(o, "{name} {v}");
        }
        family(
            o,
            "sparkles_auth_reloads_total",
            "counter",
            "Auth configuration reloads by result.",
        );
        for (i, r) in ["ok", "error"].iter().enumerate() {
            let _ = writeln!(
                o,
                "sparkles_auth_reloads_total{{result=\"{r}\"}} {}",
                get(&m.reloads[i])
            );
        }
    }
}

/// The failure a refused JWT counts as: a provider whose keys cannot be fetched is not
/// the client's fault.
fn jwt_failure(e: &JwtError) -> Failure {
    match e {
        JwtError::Malformed => Failure::Malformed,
        JwtError::Invalid(_) => Failure::Invalid,
        JwtError::Expired => Failure::Expired,
        JwtError::Unavailable(_) => Failure::Idp,
    }
}

/// Build the Cloudflare Access verifier of `policy` when its settings changed (its key
/// cache survives a reload that leaves them alone).
fn rebuild_cloudflare(
    slot: &parking_lot::RwLock<Option<(String, Arc<CloudflareAccess>)>>,
    policy: &Policy,
) -> Result<()> {
    let key = policy
        .cloudflare
        .as_ref()
        .map(|c| format!("{}|{:?}|{:?}", c.team_domain, c.audience, c.groups_claim));
    let mut slot = slot.write();
    if slot.as_ref().map(|(k, _)| k) == key.as_ref() {
        return Ok(());
    }
    *slot = match (&policy.cloudflare, key) {
        (Some(c), Some(k)) => Some((
            k,
            Arc::new(CloudflareAccess::new(
                &c.team_domain,
                c.audience.clone(),
                c.groups_claim.clone(),
            )?),
        )),
        _ => None,
    };
    Ok(())
}

/// The principal of a minted token.
fn minted(rec: TokenRecord, scheme: Scheme, access: Access) -> Principal {
    let exp = rec.expires_at();
    Principal::new(Kind::Token, &rec.id, scheme, access).with_info(PrincipalInfo {
        owner: Some(rec.owner),
        token_id: Some(rec.id),
        expires: Some(exp),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        let t = new_token();
        assert!(well_formed_token(&t), "{t}");
        assert!(!well_formed_token("spk_short"));
        assert!(!well_formed_token(&format!("xyz_{}", &t[4..])));
        let h = token_hash(&t);
        assert!(config::parse_token_hash(&h).is_some());
    }

    #[test]
    fn password_hashes() {
        let h = hash_password_with("pw", 8, 1, 1).unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=8,t=1,p=1$"), "{h}");
        assert!(verify_password(b"pw", &h));
        assert!(!verify_password(b"px", &h));
    }

    fn epoch_auth() -> (tempfile::TempDir, Auth) {
        let directory = tempfile::tempdir().unwrap();
        let config: FileConfig = toml::from_str("version = 1").unwrap();
        let auth = Auth::from_config(&config, directory.path()).unwrap();
        (directory, auth)
    }

    fn epoch_owner() -> Identity {
        Identity {
            kind: Kind::User,
            name: "epoch-owner".into(),
            groups: vec![],
            display_name: None,
        }
    }

    fn epoch_token(auth: &Auth) -> TokenRecord {
        TokenRecord {
            id: "tok_epoch_fixture".into(),
            name: "epoch fixture".into(),
            hash: token_hash(&new_token()),
            owner: epoch_owner(),
            parent: None,
            scope: super::super::Scope::all(),
            created: store::rfc3339(auth.now()),
            expires: store::rfc3339(auth.now() + 3600),
            via: "api".into(),
            client: None,
            last_used: None,
        }
    }

    #[test]
    fn token_reissue_changes_the_real_auth_epoch_without_policy_reload() {
        let (_directory, auth) = epoch_auth();
        let record = epoch_token(&auth);
        auth.tokens.insert(record.clone(), auth.now()).unwrap();
        let before = auth.epoch();
        auth.tokens
            .reissue(&record.id, auth.now())
            .unwrap()
            .unwrap();
        assert_ne!(
            auth.epoch(),
            before,
            "token reissue must invalidate already authenticated grants"
        );
        let stable = auth.epoch();
        auth.tokens.touch(&record.id, auth.now());
        assert_eq!(
            auth.epoch(),
            stable,
            "last-used bookkeeping must not revoke authority"
        );
    }

    /// A principal authenticated with `token_id` or `session`, as enforce builds it.
    fn credential_principal(token_id: Option<&str>, session: Option<[u8; 32]>) -> Principal {
        Principal::new(
            Kind::User,
            "epoch-owner",
            Scheme::Session,
            Access::of(Grants::default()),
        )
        .with_info(PrincipalInfo {
            token_id: token_id.map(str::to_string),
            session,
            ..Default::default()
        })
    }

    #[test]
    fn token_mint_keeps_the_generation_and_revocation_ends_only_that_token() {
        let (_directory, auth) = epoch_auth();
        let before = auth.epoch();
        let record = epoch_token(&auth);
        auth.tokens.insert(record.clone(), auth.now()).unwrap();
        let other = TokenRecord {
            id: "tok_epoch_other".into(),
            hash: token_hash(&new_token()),
            ..epoch_token(&auth)
        };
        auth.tokens.insert(other.clone(), auth.now()).unwrap();
        assert_eq!(auth.epoch(), before, "minting must not revoke anything");
        let revoked = credential_principal(Some(&record.id), None);
        let kept = credential_principal(Some(&other.id), None);
        assert!(auth.credential_live(&revoked));
        assert_eq!(auth.tokens.remove(&[record.id]).unwrap(), 1);
        assert_eq!(
            auth.epoch(),
            before,
            "revoking one token must not invalidate other principals"
        );
        assert!(
            !auth.credential_live(&revoked),
            "token revocation must end reads bound to that token"
        );
        assert!(auth.credential_live(&kept));
    }

    #[test]
    fn session_logout_ends_only_that_session() {
        let (_directory, auth) = epoch_auth();
        let create = || {
            auth.sessions
                .create(
                    Method::Password,
                    epoch_owner(),
                    None,
                    auth.now(),
                    auth.now() + 3600,
                )
                .unwrap()
                .1
        };
        let before = auth.epoch();
        let (digest, other) = (create(), create());
        assert_eq!(auth.epoch(), before, "sign-in must not revoke anything");
        let revoked = credential_principal(None, Some(digest));
        let kept = credential_principal(None, Some(other));
        assert!(auth.sessions.remove(&digest).unwrap().is_some());
        assert_eq!(
            auth.epoch(),
            before,
            "one logout must not invalidate other principals"
        );
        assert!(
            !auth.credential_live(&revoked),
            "session logout must end reads bound to that session"
        );
        assert!(auth.credential_live(&kept));
    }

    #[test]
    fn checked_token_mint_fails_only_after_an_exclusive_update() {
        let (_directory, auth) = epoch_auth();
        let original = auth.epoch();
        let first = epoch_token(&auth);
        assert!(
            auth.tokens
                .insert_within(first, auth.now(), usize::MAX, Some(original))
                .unwrap()
        );
        drop(auth.hold_authority_update());
        let second = TokenRecord {
            id: "tok_epoch_second".into(),
            hash: token_hash(&new_token()),
            ..epoch_token(&auth)
        };
        let error = auth
            .tokens
            .insert_within(second.clone(), auth.now(), usize::MAX, Some(original))
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<super::super::store::AuthorityChanged>()
                .is_some()
        );
        assert!(!auth.tokens.contains(&second.id));
        assert!(
            auth.tokens
                .insert_within(second, auth.now(), usize::MAX, Some(auth.epoch()))
                .unwrap()
        );
    }

    #[test]
    fn unchanged_provider_groups_do_not_revoke_an_ordinary_authentication() {
        let (_directory, auth) = epoch_auth();
        let before = auth.epoch();
        auth.refresh_owner(&epoch_owner());
        assert_eq!(auth.epoch(), before);
    }

    /// Issuing another user's session neither moves the global generation nor fails
    /// a correct password login that overlaps it (audit AC-1).
    #[tokio::test]
    async fn unrelated_session_creation_does_not_fail_a_correct_concurrent_login() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth-config.toml");
        let password = hash_password_with("pw", 8, 1, 1).unwrap();
        std::fs::write(
            &path,
            format!("version = 1\n[[users]]\nname = \"race\"\npassword = {password:?}\n"),
        )
        .unwrap();
        let (auth, _) = Auth::open(&path, directory.path()).unwrap();
        let auth = Arc::new(auth);
        let policy = auth.policy();
        auth.password(&policy, "race", "pw", None, None, None)
            .await
            .unwrap();
        let before = auth.epoch();
        auth.sessions
            .create(
                Method::Password,
                epoch_owner(),
                None,
                auth.now(),
                auth.now() + 3600,
            )
            .unwrap();
        assert_eq!(
            auth.epoch(),
            before,
            "issuing an unrelated session must not move the global generation"
        );
        let hold = auth.hold_verifications();
        let other = auth.clone();
        let pending =
            tokio::spawn(async move { other.check_password("race", "pw", None, None).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while auth.argon_load().1 == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // another user signs in while the password is checked
        auth.sessions
            .create(
                Method::Password,
                epoch_owner(),
                None,
                auth.now(),
                auth.now() + 3600,
            )
            .unwrap();
        drop(hold);
        let result = pending.await.unwrap().unwrap();
        assert!(
            result.is_some(),
            "a correct password login failed because an unrelated session was created"
        );
    }

    #[tokio::test]
    async fn password_login_completion_after_reload_cannot_issue_old_grants() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth-config.toml");
        let password = hash_password_with("pw", 8, 1, 1).unwrap();
        let config = |level| {
            format!(
                "version = 1\n[[users]]\nname = \"race\"\npassword = {password:?}\n[users.datasets]\nwiki = \"{level}\"\n"
            )
        };
        std::fs::write(&path, config("write")).unwrap();
        let (auth, _) = Auth::open(&path, directory.path()).unwrap();
        let auth = Arc::new(auth);
        let hold = auth.hold_verifications();
        let old_auth = auth.clone();
        let old = tokio::spawn(async move {
            old_auth
                .check_password_at("race", "pw", None, None, None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while auth.argon_load().1 == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("password login must be queued before reload");
        std::fs::write(&path, config("read")).unwrap();
        auth.reload().unwrap();
        drop(hold);
        let overlapped = old.await.unwrap();
        assert_eq!(
            overlapped.err().map(|e| e.failure),
            Some(Failure::Changed),
            "old password completion must not escape as issuable session authority"
        );
        let current = auth
            .check_password("race", "pw", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.level("wiki"), Some(Level::Read));
    }

    #[tokio::test]
    async fn old_basic_completion_after_reload_cannot_repopulate_current_grants() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth-config.toml");
        let password = hash_password_with("pw", 8, 1, 1).unwrap();
        let config = |level| {
            format!(
                "version = 1\n[[users]]\nname = \"race\"\npassword = {password:?}\n[users.datasets]\nwiki = \"{level}\"\n"
            )
        };
        std::fs::write(&path, config("write")).unwrap();
        let (auth, _) = Auth::open(&path, directory.path()).unwrap();
        let auth = Arc::new(auth);
        let hold = auth.hold_verifications();
        let old_auth = auth.clone();
        let old = tokio::spawn(async move {
            let policy = old_auth.policy();
            old_auth
                .password(&policy, "race", "pw", None, None, None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while auth.argon_load().1 == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("old verification must be queued before reload");
        std::fs::write(&path, config("read")).unwrap();
        auth.reload().unwrap();
        drop(hold);
        let old_principal = old.await.unwrap().unwrap();
        assert_eq!(
            old_principal.level("wiki"),
            Some(Level::Write),
            "fixture must finish its old-generation verification after reload"
        );
        let policy = auth.policy();
        let current = auth
            .password(&policy, "race", "pw", None, None, None)
            .await
            .unwrap();
        assert_eq!(
            current.level("wiki"),
            Some(Level::Read),
            "old Basic completion must not repopulate current-generation grants"
        );
    }
}
