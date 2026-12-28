//! Authentication and dataset-level authorization.
//!
//! Without an auth configuration (`serve --auth-config`) every request runs as the
//! [`Principal::local`] principal, which may do everything: the server behaves as if
//! this module did not exist. With one, [`middleware`] authenticates each request,
//! computes the permission its route needs from one table ([`need`]), and denies by
//! default.
//!
//! The permission model: per-dataset levels `read` < `write` < `admin`, granted by
//! dataset name or `*` pattern, plus the server permissions `metrics`, `federate` and
//! `server-admin`. Grants are a union; there are no deny rules.

// without the feature only the local principal and the route table remain
#![cfg_attr(not(feature = "auth"), allow(dead_code, unused_imports))]

use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod api;
pub mod contract;
pub mod logon;
pub mod oauth;
pub mod proxy;
pub mod routes;

#[cfg(feature = "auth")]
mod cert;
#[cfg(feature = "auth")]
pub mod cli;
#[cfg(feature = "auth")]
pub mod config;
#[cfg(feature = "auth")]
pub mod crypto;
#[cfg(feature = "auth")]
mod grants;
#[cfg(feature = "auth")]
mod handlers;
#[cfg(feature = "auth")]
pub mod jwt;
#[cfg(feature = "auth")]
pub mod oidc;
#[cfg(feature = "auth")]
mod policy;
#[cfg(feature = "auth")]
mod session;
#[cfg(feature = "auth")]
mod store;
#[cfg(feature = "auth")]
mod tokens;
mod view_graphs;

#[cfg(feature = "auth")]
pub use api::maintain;
pub use api::{
    PrincipalKeyer, check_websocket, cors_layer, flush, load, proxy_host_warning, public_url,
    render_metrics, restrict, routes, server_json, set_service_cache_mgmt, spawn_reload_on_sighup,
    throttle, trusted_proxy,
};
pub use contract::AuthorityFailure;
pub use proxy::Peer;
#[doc(hidden)]
pub use routes::ROUTES;
#[cfg(all(feature = "auth", feature = "mcp"))]
pub use routes::insufficient_scope;
#[cfg(feature = "mcp")]
pub use routes::mcp_authentication_required;
#[cfg(feature = "auth")]
pub use routes::protected_resource;
pub use routes::{AuthReport, Denied, McpEndpointMounted, dataset_denial, forbidden, middleware};
pub use routes::{Need, need};

#[cfg(feature = "auth")]
#[doc(hidden)]
pub use handlers::MAX_AUTH_BODY;
#[cfg(feature = "auth")]
pub use handlers::SESSION_COOKIE;
#[cfg(feature = "auth")]
pub use policy::Auth;
#[cfg(all(any(test, feature = "failpoints"), feature = "auth"))]
pub use policy::{AUTH_ATTEMPTS, TestHook, hash_password_with};
#[cfg(feature = "auth")]
pub use policy::{hash_password, new_token, token_hash};
#[cfg(feature = "auth")]
#[doc(hidden)]
pub use session::MAX_SESSIONS_PER_OWNER;
#[cfg(feature = "auth")]
pub use store::write_private;

/// Without the `auth` feature there is never an [`Auth`].
#[cfg(not(feature = "auth"))]
pub enum Auth {}

/// A dataset access level; the levels are ordered and each includes the ones below.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Read,
    Write,
    Admin,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Read => "read",
            Level::Write => "write",
            Level::Admin => "admin",
        }
    }
}

/// A server-wide permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServerPerm {
    /// `GET /$/metrics`, the full dataset list of `/api/v1/server/ready`
    Metrics,
    /// outbound HTTP from queries and updates (`SERVICE`, `LOAD <http…>`)
    Federate,
    /// everything
    ServerAdmin,
}

impl ServerPerm {
    pub const ALL: [ServerPerm; 3] = [
        ServerPerm::Metrics,
        ServerPerm::Federate,
        ServerPerm::ServerAdmin,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ServerPerm::Metrics => "metrics",
            ServerPerm::Federate => "federate",
            ServerPerm::ServerAdmin => "server-admin",
        }
    }
}

/// `*` matches any run (possibly empty) of characters; everything else matches itself.
pub fn glob(pattern: &str, name: &str) -> bool {
    sparkles::access::glob(pattern, name)
}

/// A dataset name with the branch a request chose: `ds@branch`. Grants are checked on
/// such names, so that a grant limited to some branches covers only those.
pub fn on_branch(ds: &str, branch: &str) -> String {
    format!("{ds}@{branch}")
}

/// The dataset and branch of a name checked against grants: `ds@branch`, or `ds` for
/// `main`. The branch `*` stands for any branch.
pub fn split_branch(ds: &str) -> (&str, &str) {
    ds.split_once('@').unwrap_or((ds, sparkles::branch::MAIN))
}

/// Whether branch patterns `patterns` cover every branch: `None`, or a pattern of
/// nothing but `*`, which matches any name.
fn every_branch(patterns: &Option<Vec<String>>) -> bool {
    patterns.as_ref().is_none_or(|ps| {
        ps.iter()
            .any(|p| !p.is_empty() && p.bytes().all(|b| b == b'*'))
    })
}

/// Whether branch patterns `patterns` (`None`: every branch) cover `branch`.
fn branch_covered(patterns: &Option<Vec<String>>, branch: &str) -> bool {
    branch == "*"
        || patterns
            .as_ref()
            .is_none_or(|ps| ps.iter().any(|p| glob(p, branch)))
}

/// A service of a dataset that a grant may be limited to (Fuseki's operation names,
/// and a few of Sparkles').
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Endpoint {
    /// SPARQL queries, explain, `/api/v1/datasets/{ds}/search/text`, `/api/v1/datasets/{ds}/search/geo`, the MCP query tools
    Query,
    /// SPARQL Update, the MCP update tool
    Update,
    /// Graph Store reads
    GspR,
    /// Graph Store reads and writes
    GspRw,
    Upload,
    Shacl,
    Shex,
    Diff,
    /// applying RDF Patch (`/{ds}/patch`, and a patch sent to `/{ds}`)
    Patch,
    /// every other route that reads (or, for prefixes, writes) the dataset's description
    Info,
    /// GraphQL queries (`/api/v1/datasets/{ds}/graphql`); a `query` grant covers it
    Graphql,
    /// creating, changing and deleting branches (`/api/v1/datasets/{ds}/branches/…`)
    Branches,
    /// merges and merge previews (`/api/v1/datasets/{ds}/merge`)
    Merge,
    /// replication stream, captures, settings and status (`/api/v1/datasets/{ds}/replication/…`, spec F10 §4.8)
    Replication,
}

impl Endpoint {
    pub const ALL: [Endpoint; 14] = [
        Endpoint::Query,
        Endpoint::Update,
        Endpoint::GspR,
        Endpoint::GspRw,
        Endpoint::Upload,
        Endpoint::Shacl,
        Endpoint::Shex,
        Endpoint::Diff,
        Endpoint::Patch,
        Endpoint::Info,
        Endpoint::Graphql,
        Endpoint::Branches,
        Endpoint::Merge,
        Endpoint::Replication,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Endpoint::Query => "query",
            Endpoint::Update => "update",
            Endpoint::GspR => "gsp-r",
            Endpoint::GspRw => "gsp-rw",
            Endpoint::Upload => "upload",
            Endpoint::Shacl => "shacl",
            Endpoint::Shex => "shex",
            Endpoint::Diff => "diff",
            Endpoint::Patch => "patch",
            Endpoint::Info => "info",
            Endpoint::Graphql => "graphql",
            Endpoint::Branches => "branches",
            Endpoint::Merge => "merge",
            Endpoint::Replication => "replication",
        }
    }

    pub fn parse(s: &str) -> Option<Endpoint> {
        Endpoint::ALL.into_iter().find(|e| e.as_str() == s)
    }

    /// Whether a grant for this endpoint covers a request to `e` (`gsp-rw` includes
    /// the reads of `gsp-r`, as in Fuseki, and `query` the GraphQL endpoint, which reads
    /// no more than SPARQL does).
    pub fn covers(self, e: Endpoint) -> bool {
        self == e
            || self == Endpoint::GspRw && e == Endpoint::GspR
            || self == Endpoint::Query && e == Endpoint::Graphql
    }
}

/// A dataset grant limited to some graphs, some endpoints, or both (never `admin`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restricted {
    /// dataset name or `*` pattern
    pub dataset: String,
    pub level: Level,
    /// graph names and IRI patterns; `None` is every graph
    pub graphs: Option<Vec<String>>,
    /// `None` is every endpoint
    pub endpoints: Option<Vec<Endpoint>>,
    /// the protections it lifts in its graphs, at its level
    pub lifts: Vec<String>,
    /// branch names and `*` patterns; `None` is every branch
    pub branches: Option<Vec<String>>,
    /// the `serverModels` permission of C18 §9.6
    pub server_models: bool,
    /// the incremental views the grant names in its endpoints as `view:{name}`, each
    /// declassified for the grantee (spec F13 §6.1). Naming a view opens no endpoint,
    /// so a grant that names only views reaches its dataset through no endpoint.
    pub views: Vec<String>,
}

impl Restricted {
    fn applies(&self, ds: &str, e: Option<Endpoint>) -> bool {
        let (ds, branch) = split_branch(ds);
        glob(&self.dataset, ds)
            && branch_covered(&self.branches, branch)
            && match (e, &self.endpoints) {
                (_, None) => true,
                // a grant that names only views reaches the dataset through nothing
                (None, Some(es)) => !es.is_empty(),
                (Some(e), Some(es)) => es.iter().any(|x| x.covers(e)),
            }
    }

    /// Whether the grant names views and no endpoint: it declassifies those views and
    /// grants no level, graph, protection lift or permission (spec F13 §6.1).
    pub fn view_only(&self) -> bool {
        self.endpoints.as_ref().is_some_and(|es| es.is_empty())
    }

    fn graphs(&self) -> sparkles::access::Graphs {
        match &self.graphs {
            None => sparkles::access::Graphs::All,
            Some(g) => sparkles::access::Graphs::Only(sparkles::access::GraphRule::new(
                g,
                &[INFERRED_GRAPH],
            )),
        }
    }
}

/// The graph of materialized inferences: covered only by grants that name it exactly.
pub const INFERRED_GRAPH: &str = crate::http::INFERRED_GRAPH;

/// The protections of a policy (`[[protections]]`), by dataset pattern, and the limits
/// on applying them.
#[derive(Debug, PartialEq, Eq)]
pub struct Protections {
    pub list: Vec<(String, Arc<sparkles::access::Protection>)>,
    pub limits: sparkles::access::Limits,
}

/// Dataset grants by pattern and server permissions; roles are already flattened in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grants {
    pub datasets: Vec<(String, Level)>,
    pub server: Vec<ServerPerm>,
    /// grants limited to some graphs or endpoints, or lifting protections
    pub restricted: Vec<Restricted>,
    /// the names of the roles flattened in (a protection's pattern may use them)
    pub roles: Vec<String>,
    /// the policy's protections (`None`: there are none)
    pub protections: Option<Arc<Protections>>,
    /// the datasets whose reads the policy restricts, where the marked graphs of views
    /// are hidden below `admin` (`None`: it restricts none)
    pub restricting: Option<view_graphs::Restricting>,
}

impl Grants {
    /// The highest level any matching pattern grants (independent of whether the
    /// dataset exists); `admin` everywhere with `server-admin`.
    #[cfg(test)]
    pub fn level(&self, ds: &str) -> Option<Level> {
        self.level_for(ds, None)
    }

    /// [`level`](Self::level) through endpoint `e` (any endpoint when `None`).
    pub fn level_for(&self, ds: &str, e: Option<Endpoint>) -> Option<Level> {
        if self.server.contains(&ServerPerm::ServerAdmin) {
            return Some(Level::Admin);
        }
        let name = split_branch(ds).0;
        let full = self
            .datasets
            .iter()
            .filter(|(p, _)| glob(p, name))
            .map(|(_, l)| *l);
        let restricted = self
            .restricted
            .iter()
            .filter(|r| r.applies(ds, e))
            .map(|r| r.level);
        full.chain(restricted).max()
    }

    /// The highest level granted on every branch of dataset `ds` at once: by a grant
    /// without a branch list or with a pattern that matches every name, such as `*`,
    /// or by `server-admin`.
    pub fn every_branch_level(&self, ds: &str) -> Option<Level> {
        if self.server.contains(&ServerPerm::ServerAdmin) {
            return Some(Level::Admin);
        }
        let name = split_branch(ds).0;
        let full = self
            .datasets
            .iter()
            .filter(|(p, _)| glob(p, name))
            .map(|(_, l)| *l);
        let restricted = self
            .restricted
            .iter()
            .filter(|r| every_branch(&r.branches) && glob(&r.dataset, name) && !r.view_only())
            .map(|r| r.level);
        full.chain(restricted).max()
    }

    /// The graphs of `ds` that the grants of at least `min` reach through endpoint `e`:
    /// a union, where a grant without a graph list covers every graph.
    pub fn graphs(&self, ds: &str, e: Endpoint, min: Level) -> sparkles::access::Graphs {
        use sparkles::access::Graphs;
        if self.server.contains(&ServerPerm::ServerAdmin)
            || self
                .datasets
                .iter()
                .any(|(p, l)| *l >= min && glob(p, split_branch(ds).0))
        {
            return Graphs::All;
        }
        let mut g = Graphs::none();
        for r in &self.restricted {
            if r.level >= min && r.applies(ds, Some(e)) {
                g = g.union(&r.graphs());
                if g.is_all() {
                    break;
                }
            }
        }
        g
    }

    pub fn has(&self, p: ServerPerm) -> bool {
        self.server.contains(&ServerPerm::ServerAdmin) || self.server.contains(&p)
    }

    /// The views of `ds` that grants name as `view:{name}`: those of every grant on
    /// `ds` and its branch, whatever its endpoints, since a grant reads at least.
    pub fn views(&self, ds: &str) -> Vec<String> {
        let (name, branch) = split_branch(ds);
        self.restricted
            .iter()
            .filter(|r| glob(&r.dataset, name) && branch_covered(&r.branches, branch))
            .flat_map(|r| r.views.iter().cloned())
            .collect()
    }

    /// Whether calls on `ds` may use the server's model providers where a tool makes
    /// that optional (C18 §9.6): with a grant that says so, or as an admin of `ds`.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn server_models(&self, ds: &str) -> bool {
        let name = split_branch(ds).0;
        self.level_for(ds, None) == Some(Level::Admin)
            || self
                .restricted
                .iter()
                .any(|r| r.server_models && glob(&r.dataset, name))
    }

    /// The graphs of `ds` where the grants of at least `min` reach through endpoint `e`
    /// and lift the protection `name`: a union.
    fn lifted(&self, ds: &str, e: Endpoint, min: Level, name: &str) -> sparkles::access::Graphs {
        let mut g = sparkles::access::Graphs::none();
        for r in &self.restricted {
            if r.level >= min && r.applies(ds, Some(e)) && r.lifts.iter().any(|x| x == name) {
                g = g.union(&r.graphs());
                if g.is_all() {
                    break;
                }
            }
        }
        g
    }

    /// The protections of `ds` as they apply to these grants through endpoint `e` at
    /// level `l` (`None` when the policy has none for `ds`, or `admin` lifts them all).
    pub fn triple_rules(
        &self,
        ds: &str,
        e: Endpoint,
        l: Level,
        caller: sparkles::access::Caller,
    ) -> Option<sparkles::access::TripleRules> {
        let ps = self.protections.as_ref()?;
        let mine: Vec<&Arc<sparkles::access::Protection>> = ps
            .list
            .iter()
            .filter(|(d, _)| glob(d, split_branch(ds).0))
            .map(|(_, p)| p)
            .collect();
        // admin acts on the whole dataset, as it does on every graph
        if mine.is_empty() || self.level_for(ds, None) == Some(Level::Admin) {
            return None;
        }
        let rules = mine
            .into_iter()
            .map(|p| sparkles::access::Rule {
                protection: p.clone(),
                read: self.lifted(ds, e, Level::Read, &p.name),
                write: if l >= Level::Write {
                    self.lifted(ds, e, Level::Write, &p.name)
                } else {
                    sparkles::access::Graphs::none()
                },
            })
            .collect();
        Some(sparkles::access::TripleRules {
            rules,
            caller,
            limits: ps.limits,
        })
    }

    /// Add `other`'s grants.
    pub fn extend(&mut self, other: &Grants) {
        for r in &other.roles {
            if !self.roles.contains(r) {
                self.roles.push(r.clone());
            }
        }
        if self.protections.is_none() {
            self.protections = other.protections.clone();
        }
        if self.restricting.is_none() {
            self.restricting = other.restricting.clone();
        }
        for g in &other.datasets {
            if !self.datasets.contains(g) {
                self.datasets.push(g.clone());
            }
        }
        for r in &other.restricted {
            if !self.restricted.contains(r) {
                self.restricted.push(r.clone());
            }
        }
        for s in &other.server {
            if !self.server.contains(s) {
                self.server.push(*s);
            }
        }
    }
}

/// The scope of a minted token: an upper bound, intersected with its owner's (or
/// parent's) permissions at each use. Unlike [`Grants`], `server-admin` in a scope does
/// not widen its dataset levels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default)]
    pub datasets: std::collections::BTreeMap<String, Level>,
    /// server permissions, or `"*"`: all of the owner's
    #[serde(default)]
    pub server: Vec<String>,
}

impl Scope {
    /// "Everything I have": `{"*": "admin"}` and `["*"]`.
    #[cfg(test)]
    pub fn all() -> Scope {
        Scope {
            datasets: [("*".to_string(), Level::Admin)].into(),
            server: vec!["*".into()],
        }
    }

    fn level(&self, ds: &str) -> Option<Level> {
        let ds = split_branch(ds).0;
        self.datasets
            .iter()
            .filter(|(p, _)| glob(p, ds))
            .map(|(_, l)| *l)
            .max()
    }

    fn has(&self, p: ServerPerm) -> bool {
        self.server
            .iter()
            .any(|s| s == "*" || s == p.as_str() || s == ServerPerm::ServerAdmin.as_str())
    }

    /// A short human summary: `wiki=read, *=admin; metrics`.
    pub fn summary(&self) -> String {
        let ds: Vec<String> = self
            .datasets
            .iter()
            .map(|(k, v)| format!("{k}={}", v.as_str()))
            .collect();
        let mut s = if ds.is_empty() {
            "no datasets".to_string()
        } else {
            ds.join(", ")
        };
        if !self.server.is_empty() {
            s.push_str("; ");
            s.push_str(&self.server.join(", "));
        }
        s
    }
}

/// Effective permissions: a principal's grants, narrowed by the scopes of the tokens
/// it acts through (a token chain adds one scope per link).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    pub grants: Grants,
    pub scopes: Vec<Scope>,
}

impl Access {
    pub fn of(grants: Grants) -> Access {
        Access {
            grants,
            scopes: Vec::new(),
        }
    }

    pub fn level(&self, ds: &str) -> Option<Level> {
        self.level_for(ds, None)
    }

    /// [`level`](Self::level) through endpoint `e` (any endpoint when `None`).
    pub fn level_for(&self, ds: &str, e: Option<Endpoint>) -> Option<Level> {
        let mut l = self.grants.level_for(ds, e)?;
        for s in &self.scopes {
            l = l.min(s.level(ds)?);
        }
        Some(l)
    }

    /// Whether the grants show only some graphs of `ds` through endpoint `e` (for
    /// reading, or for writing at a level that writes).
    pub fn graphs_limited(&self, ds: &str, e: Endpoint) -> bool {
        let Some(l) = self.level_for(ds, Some(e)) else {
            return self.level_for(ds, None).is_some();
        };
        !(self.grants.graphs(ds, e, Level::Read).is_all()
            && (l < Level::Write || self.grants.graphs(ds, e, Level::Write).is_all()))
    }

    /// The graph view of `ds` through endpoint `e`: `None` when it covers every graph
    /// the level allows (or the dataset is not granted at all), and no graph when other
    /// endpoints are granted but not `e`.
    pub fn view(
        &self,
        ds: &str,
        e: Endpoint,
        caller: sparkles::access::Caller,
    ) -> Option<sparkles::access::GraphAccess> {
        let Some(l) = self.level_for(ds, Some(e)) else {
            self.level_for(ds, None)?;
            return Some(sparkles::access::GraphAccess::graphs(
                sparkles::access::Graphs::none(),
                sparkles::access::Graphs::none(),
            ));
        };
        let read = self.grants.graphs(ds, e, Level::Read);
        let write = if l >= Level::Write {
            self.grants.graphs(ds, e, Level::Write)
        } else {
            sparkles::access::Graphs::none()
        };
        let graphs_all = read.is_all() && (l < Level::Write || write.is_all());
        let a = match self.grants.triple_rules(ds, e, l, caller) {
            Some(rules) => sparkles::access::GraphAccess::with_triples(read, write, rules),
            None if graphs_all => return None,
            None => sparkles::access::GraphAccess::graphs(read, write),
        };
        if graphs_all && a.triples.is_none() {
            return None;
        }
        Some(a)
    }

    /// The views of `ds` that grants name (`view:{name}`), while every scope still
    /// reaches `ds` at `read`.
    pub fn views(&self, ds: &str) -> Vec<String> {
        if self.scopes.iter().any(|s| s.level(ds).is_none()) {
            return Vec::new();
        }
        self.grants.views(ds)
    }

    pub fn has(&self, p: ServerPerm) -> bool {
        self.grants.has(p) && self.scopes.iter().all(|s| s.has(p))
    }

    /// [`Grants::server_models`], for a principal whose scopes still reach `ds`.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn server_models(&self, ds: &str) -> bool {
        self.level_for(ds, None).is_some() && self.grants.server_models(ds)
    }
}

/// What kind of caller a principal is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// auth is disabled: everything is allowed
    Local,
    Anonymous,
    /// a configured user (HTTP Basic, or a UI password login)
    User,
    /// an API token (static or minted)
    Token,
    /// a UI login through the OIDC provider
    Oidc,
    /// trusted headers from a forward-auth proxy
    Proxy,
    /// a client certificate (`[tls]`)
    Cert,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Local => "local",
            Kind::Anonymous => "anonymous",
            Kind::User => "user",
            Kind::Token => "token",
            Kind::Oidc => "oidc",
            Kind::Proxy => "proxy",
            Kind::Cert => "cert",
        }
    }
}

/// How the request authenticated (the access log's `auth` field, whoami's `method`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    None,
    Basic,
    Bearer,
    Session,
    Proxy,
    Mtls,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::None => "none",
            Scheme::Basic => "basic",
            Scheme::Bearer => "bearer",
            Scheme::Session => "session",
            Scheme::Proxy => "proxy",
            Scheme::Mtls => "mtls",
        }
    }
}

/// An identity that can own tokens and sessions: a configured user, or an OIDC or
/// proxy account with the groups it had when it signed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub kind: Kind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(
        default,
        rename = "displayName",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
}

impl Identity {
    /// `user:bob`, `oidc:alice@example.org`
    pub fn log_name(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.name)
    }
}

/// What a provider or proxy said about an identity's mail address when it vouched
/// for the identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmailClaim {
    /// an address it verified
    Verified(String),
    /// no verified address: the address is unverified, malformed or absent
    Unverified,
    /// nothing either way
    Unknown,
}

impl EmailClaim {
    /// The OIDC `email` claim when `email_verified` is true (OIDC Core 5.1); some
    /// providers send the flag as the string `"true"`.
    pub fn of_claims(claims: &serde_json::Map<String, serde_json::Value>) -> EmailClaim {
        let Some(email) = claims.get("email").and_then(serde_json::Value::as_str) else {
            return EmailClaim::Unknown;
        };
        let verified = match claims.get("email_verified") {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::String(s)) => s == "true",
            _ => false,
        };
        if verified && crate::notify::config::check_address(email).is_ok() {
            EmailClaim::Verified(email.to_string())
        } else {
            EmailClaim::Unverified
        }
    }

    /// The address of a verified Cloudflare Access assertion. Access authenticates the
    /// user under the `email` claim of the assertion it signs and sends no
    /// `email_verified`, so the claim itself is the verified address. A service token's
    /// assertion names no user and has none.
    pub fn of_access(claims: &serde_json::Map<String, serde_json::Value>) -> EmailClaim {
        match claims.get("email").and_then(serde_json::Value::as_str) {
            Some(e) if crate::notify::config::check_address(e).is_ok() => {
                EmailClaim::Verified(e.to_string())
            }
            _ => EmailClaim::Unverified,
        }
    }
}

/// Details of an authenticated principal beyond its permissions.
#[derive(Clone, Debug, Default)]
pub struct PrincipalInfo {
    /// who tokens minted by this principal belong to (`None`: anonymous, static token)
    pub owner: Option<Identity>,
    /// the minted token in use (the parent of tokens it mints)
    pub token_id: Option<String>,
    /// a static token from the configuration (cannot mint)
    pub static_token: bool,
    /// an access token or assertion of the identity provider (cannot mint: it is the
    /// provider's short-lived credential, not a person at the UI)
    pub idp_token: bool,
    /// Unix seconds at which the credential (token or session) expires
    pub expires: Option<i64>,
    /// the CSRF token an ambient principal (session, proxy or certificate) must send
    pub csrf: Option<String>,
    /// digest of the session id (sessions only)
    pub session: Option<[u8; 32]>,
    /// the `sparkles:` scopes of an OIDC access token that limit it (the last entry of
    /// its access's scopes), for the scope challenges of `/mcp`; `None` when the
    /// token is not limited by scopes
    pub oauth_scopes: Option<Vec<String>>,
    /// the client certificate in use, which revocation or expiry can end before the
    /// connection does
    pub cert: Option<Arc<sparkles_tls::client_auth::VerifiedCert>>,
}

/// How a principal's grants limit one dataset (`whoami`).
pub struct Limits {
    /// some endpoint sees only some graphs
    pub graphs: bool,
    /// protections hide some triples or keep them from being written
    pub triples: bool,
    /// the endpoints it may use, when not all of them
    pub endpoints: Option<Vec<Endpoint>>,
}

/// The caller of a request, inserted into the request extensions by [`middleware`].
/// Later layers and handlers read it with `Extension<Principal>`; [`Principal::id`] is a
/// stable key (never a credential).
#[derive(Clone)]
pub struct Principal {
    pub kind: Kind,
    /// user name, token id, or OIDC / proxy account name
    pub name: Arc<str>,
    pub scheme: Scheme,
    access: Arc<Access>,
    pub info: Arc<PrincipalInfo>,
    /// the branch the request chose: dataset names without one are checked on it
    pub branch: Option<Arc<str>>,
    /// graph IRIs or `*` patterns hidden from this principal's reads on top of its
    /// grants (`reviewedOnly` of `POST /api/v1/datasets/{ds}/ai/asks` hides agent memory)
    hidden: Option<Arc<[String]>>,
    reviewed_only: bool,
    /// the disclosure guard of reports graphs (spec C22 §6); without one, no guarded
    /// graph is proven for a restricted view
    guard: Option<Arc<crate::graphrag::guard::Guard>>,
    /// the server's access epoch read before this principal was authenticated, when the
    /// policy decides its views; a long-lived read ends once the epoch moves (C22 §6.3)
    epoch: Option<u64>,
    /// the owner of this caller's private stored queries, its kind-qualified log name
    /// (`user:bob`), set from `kind` and `name` when the principal is made
    stored_owner: Option<Arc<str>>,
}

impl std::fmt::Debug for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Principal")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("scheme", &self.scheme)
            .finish()
    }
}

impl Principal {
    /// Auth disabled: everything is allowed.
    pub fn local() -> Principal {
        static LOCAL: std::sync::LazyLock<Principal> = std::sync::LazyLock::new(|| Principal {
            kind: Kind::Local,
            name: "".into(),
            scheme: Scheme::None,
            access: Arc::new(Access::of(Grants {
                server: vec![ServerPerm::ServerAdmin],
                ..Default::default()
            })),
            info: Arc::default(),
            branch: None,
            hidden: None,
            reviewed_only: false,
            guard: None,
            epoch: None,
            stored_owner: None,
        });
        LOCAL.clone()
    }

    pub fn new(kind: Kind, name: &str, scheme: Scheme, access: Access) -> Principal {
        let stored_owner = (!matches!(kind, Kind::Local | Kind::Anonymous) && !name.is_empty())
            .then(|| format!("{}:{name}", kind.as_str()).into());
        Principal {
            kind,
            name: name.into(),
            scheme,
            access: Arc::new(access),
            info: Arc::default(),
            branch: None,
            hidden: None,
            reviewed_only: false,
            guard: None,
            epoch: None,
            stored_owner,
        }
    }

    /// A replication peer authenticated by a verified mTLS client certificate whose leaf
    /// SPKI SHA-256 appears in the static peer roster (spec F10 §4.8).
    /// Grants whole-dataset read access on the `replication` endpoint only.
    pub fn mtls_peer(name: &str, datasets: &[String]) -> Principal {
        let patterns: Vec<String> = if datasets.is_empty() {
            vec!["*".into()]
        } else {
            datasets.to_vec()
        };
        let restricted = patterns
            .into_iter()
            .map(|dataset| Restricted {
                dataset,
                level: Level::Read,
                graphs: None,
                endpoints: Some(vec![Endpoint::Replication]),
                lifts: Vec::new(),
                branches: None,
                server_models: false,
                views: Vec::new(),
            })
            .collect();
        let grants = Grants {
            restricted,
            ..Grants::default()
        };
        Principal::new(
            Kind::Token,
            &format!("peer:{name}"),
            Scheme::Mtls,
            Access {
                grants,
                scopes: Vec::new(),
            },
        )
    }

    /// Whether the grants name a dataset.
    pub fn grants_datasets(&self) -> bool {
        let g = &self.access.grants;
        !g.datasets.is_empty() || !g.restricted.is_empty()
    }

    /// This principal with the server's disclosure guard, which proves guarded graphs
    /// for its restricted views.
    /// `epoch` is [`AppState::access_epoch`](crate::state::AppState::access_epoch) read
    /// before the principal was authenticated.
    pub fn with_guard(
        mut self,
        guard: Arc<crate::graphrag::guard::Guard>,
        epoch: u64,
    ) -> Principal {
        self.guard = Some(guard);
        self.epoch = Some(epoch);
        self
    }

    /// The access epoch this principal's views were decided under, when a policy decides
    /// them.
    pub fn access_epoch(&self) -> Option<u64> {
        self.epoch
    }

    pub fn with_info(mut self, info: PrincipalInfo) -> Principal {
        self.info = Arc::new(info);
        self
    }

    pub fn is_local(&self) -> bool {
        self.kind == Kind::Local
    }

    /// Whether an OIDC access token's `sparkles:` scopes limit this principal.
    pub fn oauth_scoped(&self) -> bool {
        self.info.oauth_scopes.is_some()
    }

    /// This principal with its grants alone, without the bound of its OAuth scopes:
    /// what a token with more scopes could do. Used only to decide whether a scope
    /// challenge would help and which tools to list, never to authorize.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn without_oauth_scopes(&self) -> Principal {
        if !self.oauth_scoped() {
            return self.clone();
        }
        let mut access = (*self.access).clone();
        access.scopes.pop();
        let mut p = self.clone();
        p.access = Arc::new(access);
        p
    }

    pub fn is_anonymous(&self) -> bool {
        self.kind == Kind::Anonymous
    }

    /// The name that identifies this caller as the owner of private stored queries: its
    /// kind-qualified log name (`user:bob`, `oidc:…`, `token:tok_…`, `token:cfg-NAME`),
    /// so that callers of different kinds with one name never share an owner. `None` for
    /// the anonymous and the local caller, which have no identity of their own.
    pub fn identity(&self) -> Option<&str> {
        self.stored_owner.as_deref()
    }

    /// The account behind this caller, such as `user:bob`. A minted token and a session
    /// have the account of the user they belong to, so two credentials of one user are
    /// one account. `None` for a token of the configuration file, the anonymous caller
    /// and the local one, which belong to nobody that the server knows.
    pub fn account(&self) -> Option<String> {
        self.info.owner.as_ref().map(Identity::log_name)
    }

    /// This caller as the stored-query catalog sees it on dataset `ds`, naming the
    /// private queries of `owner` when given.
    pub fn viewer<'a>(&'a self, ds: &str, owner: Option<&'a str>) -> sparkles::stored::Viewer<'a> {
        sparkles::stored::Viewer {
            name: self.identity(),
            admin: self.can(ds, Level::Admin),
            owner,
            trusted: false,
        }
    }

    /// Session, proxy and certificate principals: the browser attaches their credential
    /// by itself. A replication peer's certificate is not a browser's.
    pub fn is_ambient(&self) -> bool {
        matches!(self.scheme, Scheme::Session | Scheme::Proxy)
            || self.kind == Kind::Cert && self.scheme == Scheme::Mtls
    }

    /// Only an interactive principal may approve CLI logins.
    pub fn is_interactive(&self) -> bool {
        self.is_ambient()
    }

    /// This principal with the graphs that `patterns` match hidden from its reads, in
    /// every dataset, whatever its grants say.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn hiding_graphs(mut self, patterns: &[String]) -> Principal {
        self.hidden = (!patterns.is_empty()).then(|| patterns.into());
        self
    }

    /// Hide unreviewed inputs and any materialized facts that depend on them.
    pub fn reviewed_only(self, patterns: &[String]) -> Principal {
        let mut principal = self.hiding_graphs(patterns);
        principal.reviewed_only = true;
        principal
    }

    /// This principal for a request that chose branch `branch`.
    pub fn on_branch(mut self, branch: Option<&str>) -> Principal {
        self.branch = branch.map(Arc::from);
        self
    }

    /// `ds` as grants check it: with the request's branch unless it names one.
    fn qualified<'a>(&self, ds: &'a str) -> std::borrow::Cow<'a, str> {
        match &self.branch {
            Some(b) if !ds.contains('@') => on_branch(ds, b).into(),
            _ => ds.into(),
        }
    }

    /// The level granted on dataset `ds` (whether or not it exists), on the request's
    /// branch unless `ds` names one (`ds@branch`).
    pub fn level(&self, ds: &str) -> Option<Level> {
        self.access.level(&self.qualified(ds))
    }

    /// Whether this principal administers all of dataset `ds`: `admin` on every branch,
    /// for every graph. Source holds name commits of any branch, so their routes and a
    /// branch deletion that releases them need it.
    pub fn admin_everywhere(&self, ds: &str) -> bool {
        self.admin_every_branch(ds) && !self.restricted(split_branch(ds).0)
    }

    /// Whether this principal holds `admin` on every branch of dataset `ds` at once, by a
    /// grant that names no branch list or one that matches every name. State that every
    /// branch shares, such as the ontology import map, needs it, since a grant limited
    /// to some branches must not change what the others read.
    pub fn admin_every_branch(&self, ds: &str) -> bool {
        if self.is_local() {
            return true;
        }
        let name = split_branch(ds).0;
        let mut level = self.access.grants.every_branch_level(name);
        for s in &self.access.scopes {
            level = level.and_then(|l| s.level(name).map(|m| l.min(m)));
        }
        level.is_some_and(|l| l >= Level::Admin)
    }

    /// The highest level granted on any branch of `ds`.
    pub fn level_any_branch(&self, ds: &str) -> Option<Level> {
        self.access.level(&on_branch(split_branch(ds).0, "*"))
    }

    pub fn can(&self, ds: &str, need: Level) -> bool {
        self.level(ds).is_some_and(|l| l >= need)
    }

    /// The level granted on `ds` through endpoint `e`.
    pub fn level_at(&self, ds: &str, e: Endpoint) -> Option<Level> {
        self.access.level_for(&self.qualified(ds), Some(e))
    }

    /// Whether `need` is granted on `ds` through endpoint `e`.
    pub fn can_at(&self, ds: &str, e: Endpoint, need: Level) -> bool {
        self.level_at(ds, e).is_some_and(|l| l >= need)
    }

    /// The graphs of `ds` this principal reads and writes through endpoint `e`, when
    /// its grants do not cover every graph (`None` otherwise, and always without auth).
    pub fn view(&self, ds: &str, e: Endpoint) -> Option<Arc<sparkles::access::GraphAccess>> {
        let qualified = self.qualified(ds);
        let view = if self.is_local() {
            None
        } else {
            self.access.view(&qualified, e, self.caller())
        };
        // the graph of a view that nobody declassified can restate what a rule hides
        let view = match &self.access.grants.restricting {
            Some(r) if !self.is_local() && !self.can(ds, Level::Admin) => r.hide(&qualified, view),
            _ => view,
        };
        // reports graphs are readable only when the guard proves the view covers what
        // their builds read; an unrestricted view has nothing to prove
        let view = view.map(|v| crate::graphrag::guard::apply(v, self.guard.as_ref()));
        let mut v = match &self.hidden {
            None => view?,
            Some(hidden) => {
                let mut v = view.unwrap_or_else(sparkles::access::GraphAccess::all);
                if self.reviewed_only {
                    v.read = v.read.supported();
                }
                for p in hidden.iter() {
                    v.read = v.read.without_pattern(p);
                    v.write = v.write.without_pattern(p);
                }
                v
            }
        };
        // the views that grants name (spec F13 §6.1), and the caller as audit records of
        // view decisions name it; a principal whose reads hide graphs whatever its
        // grants say reads no view by name
        let names = match &self.hidden {
            Some(_) => Vec::new(),
            None => self.access.views(&qualified),
        };
        let id = self.id();
        v.views = sparkles::access::ViewGrants::new(names, Some(id.as_str()));
        Some(Arc::new(v))
    }

    /// The grants that decide this principal's reads of the views of `ds` (spec F13
    /// §6.1), or `None` when it may not query `ds` at all and so reads no view of it.
    /// `Some(None)` reads every quad. [`view`](Self::view) gives `None` both to a
    /// principal that reads every quad and, for some endpoints, to one without access,
    /// and the view runtime's decision takes `None` as every quad, so a surface that
    /// decides a view read for a request, such as an MCP tool or the web UI, asks
    /// this instead and refuses on `None`.
    pub fn view_reader(&self, ds: &str) -> Option<Option<Arc<sparkles::access::GraphAccess>>> {
        self.can_at(ds, Endpoint::Query, Level::Read)
            .then(|| self.view(ds, Endpoint::Query))
    }

    /// What a protection's pattern may know of this caller: its name (the owner's for
    /// a minted token, none when anonymous), its roles and its groups.
    pub fn caller(&self) -> sparkles::access::Caller {
        let user = match self.kind {
            Kind::Local | Kind::Anonymous => None,
            // a minted token acts for its owner; a static token's id is `cfg-<name>`
            Kind::Token => Some(match &self.info.owner {
                Some(o) => o.name.clone(),
                None => self
                    .name
                    .strip_prefix("cfg-")
                    .unwrap_or(&self.name)
                    .to_string(),
            }),
            _ => Some(self.name.to_string()),
        };
        let mut roles = self.access.grants.roles.clone();
        roles.sort();
        sparkles::access::Caller {
            user,
            roles,
            groups: self
                .info
                .owner
                .as_ref()
                .map(|o| o.groups.clone())
                .unwrap_or_default(),
        }
    }

    /// The subjects of the catalog grants that cover this caller (spec C30, phase 3B).
    ///
    /// A caller is covered by its kind-qualified name (`user:bob`, `token:tok_…`,
    /// `token:cfg-NAME`, `oidc:…`, `proxy:…`, `cert:…`) or by `anonymous`, by its roles
    /// (`role:NAME`) and by its groups (`group:NAME`). A minted token also has the
    /// subjects of its owner. Token and OAuth scopes bound server permissions, and the
    /// catalog belongs to the server, so a scope that does not hold every server
    /// permission leaves only a grant to the token itself.
    pub fn grant_subjects(&self) -> Vec<String> {
        let mut out = Vec::new();
        let bounded = !self
            .access
            .scopes
            .iter()
            .all(|s| s.has(ServerPerm::ServerAdmin));
        if let Some(name) = self.log_name()
            && (!bounded || self.kind == Kind::Token)
        {
            out.push(name);
        }
        if !bounded && !self.is_anonymous() {
            out.extend(self.account());
            let caller = self.caller();
            out.extend(caller.roles.iter().map(|r| format!("role:{r}")));
            out.extend(caller.groups.iter().map(|g| format!("group:{g}")));
        }
        out
    }

    /// Whether some endpoint of `ds` shows this principal only some of its graphs.
    pub fn restricted(&self, ds: &str) -> bool {
        !self.is_local()
            && Endpoint::ALL
                .into_iter()
                .any(|e| self.view(ds, e).is_some())
    }

    /// How this principal's grants limit `ds`, for `whoami`: whether some endpoint sees
    /// only some graphs, and the endpoints it may use when not all of them. `None` when
    /// nothing is limited.
    pub fn limits(&self, ds: &str) -> Option<Limits> {
        if self.is_local() {
            return None;
        }
        let allowed: Vec<Endpoint> = Endpoint::ALL
            .into_iter()
            .filter(|e| self.can_at(ds, *e, Level::Read))
            .collect();
        let views: Vec<_> = allowed.iter().filter_map(|e| self.view(ds, *e)).collect();
        let qualified = self.qualified(ds);
        let graphs = allowed
            .iter()
            .any(|e| self.access.graphs_limited(&qualified, *e));
        let triples = views.iter().any(|v| v.triples.is_some());
        let endpoints = (allowed.len() < Endpoint::ALL.len()).then_some(allowed);
        (graphs || triples || endpoints.is_some()).then_some(Limits {
            graphs,
            triples,
            endpoints,
        })
    }

    /// `server-admin` implies every server permission.
    pub fn has(&self, p: ServerPerm) -> bool {
        self.access.has(p)
    }

    /// Whether this principal may have the server's model providers write for it on
    /// `ds` when a tool makes that optional (the `serverModels` permission of C18 §9.6).
    /// The local principal of a server without auth may.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn server_models(&self, ds: &str) -> bool {
        self.is_local() || self.access.server_models(&self.qualified(ds))
    }

    /// A stable key for this principal (its log name, `local` without auth): what rate
    /// limiters and audit records key on.
    pub fn id(&self) -> String {
        self.log_name().unwrap_or_else(|| "local".into())
    }

    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    /// [`Principal::id`] together with the bound of an OIDC access token's scopes, for
    /// what must not pass between two tokens of one account with different scopes, such
    /// as MCP tasks and legacy sessions. With a scope bound it is the JSON array
    /// `["oidc:alice@example.org",["sparkles:read"]]`, which no [`Principal::id`]
    /// equals (those start with a kind's name) and whose escaping keeps any account
    /// name and scope apart.
    pub fn access_id(&self) -> String {
        match &self.info.oauth_scopes {
            Some(scopes) => {
                let mut s = scopes.clone();
                s.sort();
                s.dedup();
                serde_json::json!([self.id(), s]).to_string()
            }
            None => self.id(),
        }
    }

    /// The key of per-client rate limits: the owner of a minted token or a session
    /// (`user:bob`), so that all the credentials of one owner share one budget; else
    /// [`Principal::id`] (a static token of the configuration is a client of its own).
    pub fn rate_key(&self) -> String {
        match &self.info.owner {
            Some(o) if !self.info.static_token => o.log_name(),
            _ => self.id(),
        }
    }

    /// `anonymous`, `user:bob`, `token:tok_…`, `oidc:…`, `proxy:…`; `None` when auth is
    /// disabled.
    pub fn log_name(&self) -> Option<String> {
        match self.kind {
            Kind::Local => None,
            Kind::Anonymous => Some("anonymous".into()),
            k => Some(format!("{}:{}", k.as_str(), self.name)),
        }
    }

    /// The `access` field of a dataset in listings: absent when auth is disabled.
    pub fn access(&self, ds: &str) -> Option<Level> {
        if self.is_local() {
            None
        } else {
            self.level(ds)
        }
    }

    /// The server permissions held, for `whoami`.
    pub fn server_perms(&self) -> Vec<ServerPerm> {
        if self.has(ServerPerm::ServerAdmin) {
            return vec![ServerPerm::ServerAdmin];
        }
        ServerPerm::ALL
            .into_iter()
            .filter(|p| self.has(*p))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_questions_require_inference_support_and_exclude_agent_graphs() {
        let principal = Principal::local().reviewed_only(&["urn:agent:*".into()]);
        let view = principal.view("ds", Endpoint::Query).unwrap();
        assert!(!view.read.allows_named_iri("urn:agent:memory"));
        assert!(view.read.allows_named_iri(INFERRED_GRAPH));
        assert!(view.hides_triples());
        assert!(Principal::local().view("ds", Endpoint::Query).is_none());
    }

    #[test]
    fn stored_query_owners_carry_their_kind() {
        let who = |kind, scheme| Principal::new(kind, "bob", scheme, Access::of(Grants::default()));
        // a Basic-auth user and a UI session of the same user are one owner
        assert_eq!(who(Kind::User, Scheme::Basic).identity(), Some("user:bob"));
        assert_eq!(
            who(Kind::User, Scheme::Session).identity(),
            Some("user:bob")
        );
        // callers of other kinds with the same name are not
        assert_eq!(
            who(Kind::Oidc, Scheme::Session).identity(),
            Some("oidc:bob")
        );
        assert_eq!(
            who(Kind::Proxy, Scheme::Proxy).identity(),
            Some("proxy:bob")
        );
        assert_eq!(
            who(Kind::Token, Scheme::Bearer).identity(),
            Some("token:bob")
        );
        assert_eq!(who(Kind::Anonymous, Scheme::None).identity(), None);
        assert_eq!(Principal::local().identity(), None);
    }

    #[test]
    fn globs() {
        assert!(glob("*", "anything"));
        assert!(glob("*", ""));
        assert!(glob("wiki", "wiki"));
        assert!(!glob("wiki", "wiki2"));
        assert!(glob("wiki-*", "wiki-"));
        assert!(glob("wiki-*", "wiki-sandbox"));
        assert!(!glob("wiki-*", "wiki"));
        assert!(glob("team-*-prod", "team-a-prod"));
        assert!(glob("team-*-prod", "team--prod"));
        assert!(!glob("team-*-prod", "team-a-dev"));
        assert!(glob("*a*b*", "xxaxxbxx"));
        assert!(!glob("*a*b*", "xxbxxaxx"));
        assert!(!glob("Wiki", "wiki"));
        assert!(glob("a**", "abc"));
    }

    #[test]
    fn levels_union_and_server_admin() {
        let g = Grants {
            datasets: vec![
                ("wiki".into(), Level::Write),
                ("team-*".into(), Level::Read),
                ("*".into(), Level::Read),
                ("team-a".into(), Level::Admin),
            ],
            server: vec![ServerPerm::Metrics],
            ..Default::default()
        };
        assert_eq!(g.level("wiki"), Some(Level::Write));
        assert_eq!(g.level("team-a"), Some(Level::Admin));
        assert_eq!(g.level("team-b"), Some(Level::Read));
        assert_eq!(g.level("other"), Some(Level::Read));
        assert!(g.has(ServerPerm::Metrics));
        assert!(!g.has(ServerPerm::Federate));
        let none = Grants::default();
        assert_eq!(none.level("wiki"), None);
        let admin = Grants {
            datasets: vec![],
            server: vec![ServerPerm::ServerAdmin],
            ..Default::default()
        };
        assert_eq!(admin.level("anything"), Some(Level::Admin));
        assert!(admin.has(ServerPerm::Federate));
        let p = Principal::local();
        let bob = Access {
            grants: g.clone(),
            scopes: vec![Scope {
                datasets: [("team-*".to_string(), Level::Admin)].into(),
                server: vec![],
            }],
        };
        assert_eq!(bob.level("team-a"), Some(Level::Admin));
        assert_eq!(bob.level("team-b"), Some(Level::Read));
        assert_eq!(bob.level("wiki"), None);
        assert!(!bob.has(ServerPerm::Metrics));
        let all = Access {
            grants: g.clone(),
            scopes: vec![Scope::all(), Scope::all()],
        };
        assert_eq!(all.level("wiki"), Some(Level::Write));
        assert!(all.has(ServerPerm::Metrics));
        assert!(!all.has(ServerPerm::Federate));
        // server-admin in a scope does not widen its datasets
        let narrow = Access {
            grants: admin.clone(),
            scopes: vec![Scope {
                datasets: [("wiki".to_string(), Level::Read)].into(),
                server: vec!["server-admin".into()],
            }],
        };
        assert_eq!(narrow.level("wiki"), Some(Level::Read));
        assert_eq!(narrow.level("other"), None);
        assert!(narrow.has(ServerPerm::Metrics));
        assert!(p.can("x", Level::Admin));
        assert_eq!(p.access("x"), None);
        assert_eq!(p.log_name(), None);
    }
}

#[cfg(test)]
mod every_branch_tests {
    use super::*;

    fn restricted(branches: Option<&[&str]>, level: Level) -> Restricted {
        Restricted {
            dataset: "d".into(),
            level,
            graphs: None,
            endpoints: None,
            lifts: Vec::new(),
            branches: branches.map(|b| b.iter().map(|s| s.to_string()).collect()),
            server_models: false,
            views: Vec::new(),
        }
    }

    /// Source holds need admin on every branch: a grant limited to some branches does
    /// not give it, even when it names `main` (spec C25 §7).
    #[test]
    fn only_grants_reaching_every_branch_cover_every_branch() {
        let main_only = Grants {
            restricted: vec![restricted(Some(&["main"]), Level::Admin)],
            ..Default::default()
        };
        assert_eq!(main_only.level_for("d", None), Some(Level::Admin));
        assert_eq!(main_only.every_branch_level("d"), None);
        let all = Grants {
            restricted: vec![restricted(None, Level::Admin)],
            ..Default::default()
        };
        assert_eq!(all.every_branch_level("d@dev"), Some(Level::Admin));
        // a wildcard branch list is every branch, a narrower pattern is not
        let wildcard = Grants {
            restricted: vec![restricted(Some(&["dev", "*"]), Level::Admin)],
            ..Default::default()
        };
        assert_eq!(wildcard.every_branch_level("d"), Some(Level::Admin));
        let prefixed = Grants {
            restricted: vec![restricted(Some(&["release-*"]), Level::Admin)],
            ..Default::default()
        };
        assert_eq!(prefixed.every_branch_level("d"), None);
        let full = Grants {
            datasets: vec![("d".into(), Level::Write)],
            ..Default::default()
        };
        assert_eq!(full.every_branch_level("d"), Some(Level::Write));
        let server = Grants {
            server: vec![ServerPerm::ServerAdmin],
            ..Default::default()
        };
        assert_eq!(server.every_branch_level("x"), Some(Level::Admin));
    }
}
