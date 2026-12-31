//! The auth configuration file (TOML): parsing, validation and warnings.

use super::{Level, ServerPerm};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// `[anonymous]`, `[roles.NAME]`: grants without roles.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantsCfg {
    #[serde(default)]
    pub datasets: BTreeMap<String, Level>,
    #[serde(default)]
    pub server: Vec<ServerPerm>,
    #[serde(default)]
    pub grants: Vec<GrantCfg>,
}

/// `[[….grants]]`: a dataset grant limited to some graphs or endpoints.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantCfg {
    /// a dataset name or `*` pattern
    pub dataset: String,
    /// `read` or `write`
    pub level: Level,
    /// graph IRIs, IRI patterns with `*`, and `urn:x-arq:DefaultGraph` (or `default`);
    /// absent: every graph
    #[serde(default)]
    pub graphs: Option<Vec<String>>,
    /// endpoint names, and `view:{name}` for an incremental view the grant
    /// declassifies (spec F13 §6.1); absent: every endpoint
    #[serde(default)]
    pub endpoints: Option<Vec<String>>,
    /// names of `[[protections]]` this grant lifts in its graphs, at its level
    #[serde(default)]
    pub lifts: Vec<String>,
    /// branch names and `*` patterns the grant covers; absent: every branch
    #[serde(default)]
    pub branches: Option<Vec<String>>,
    /// whether calls on the dataset may use the server's model providers where a tool
    /// makes that optional, such as `explain_query` with `useServerModel` (C18 §9.6)
    #[serde(default)]
    pub server_models: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Inferences {
    Hide,
    Show,
    Supported,
}

/// `[[protections]]`: triples of a dataset that only grants lifting the protection
/// read or write.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtectionCfg {
    /// the name grants lift it by
    pub name: String,
    /// a dataset name or `*` pattern
    pub dataset: String,
    /// predicate IRIs and IRI patterns with `*`; absent: every predicate
    #[serde(default)]
    pub predicates: Option<Vec<String>>,
    /// subject classes; absent: every subject
    #[serde(default)]
    pub classes: Option<Vec<String>>,
    /// instances of subclasses (through rdfs:subClassOf) count too
    #[serde(default = "yes")]
    pub subclasses: bool,
    /// the graphs it applies in; absent: every graph
    #[serde(default)]
    pub graphs: Option<Vec<String>>,
    /// a SPARQL group graph pattern that lets a matched triple through when it has a
    /// solution for the triple and the caller
    #[serde(default)]
    pub pattern: Option<String>,
    /// prefixes of the pattern
    #[serde(default)]
    pub prefixes: BTreeMap<String, String>,
    /// How the protection treats `urn:x-sparkles:inferred`: `"hide"` (default), `"show"`,
    /// or `"supported"`.
    #[serde(default)]
    pub inferences: Option<Inferences>,
}

fn yes() -> bool {
    true
}

/// `[protection_limits]`: what applying protections may cost.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtectionLimitsCfg {
    /// the most quads one caller's protections may hide at one commit
    #[serde(default = "max_hidden_quads")]
    pub max_hidden_quads: u64,
    /// the most solutions a protection's pattern may have
    #[serde(default = "max_pattern_rows")]
    pub max_pattern_rows: u64,
}

impl Default for ProtectionLimitsCfg {
    fn default() -> Self {
        ProtectionLimitsCfg {
            max_hidden_quads: max_hidden_quads(),
            max_pattern_rows: max_pattern_rows(),
        }
    }
}

fn max_hidden_quads() -> u64 {
    sparkles::access::Limits::default().max_hidden
}
fn max_pattern_rows() -> u64 {
    sparkles::access::Limits::default().max_pattern_rows
}

impl ProtectionCfg {
    /// The protection, once [`FileConfig::validate`] has accepted it.
    pub fn protection(&self) -> sparkles::access::Protection {
        sparkles::access::Protection {
            name: self.name.clone(),
            predicates: self.predicates.clone(),
            classes: self.classes.clone(),
            subclasses: self.subclasses,
            graphs: {
                let graphs = self.graphs.as_ref().map(|g| {
                    sparkles::access::Graphs::Only(sparkles::access::GraphRule::new(
                        g,
                        &[super::INFERRED_GRAPH],
                    ))
                });
                if matches!(self.inferences, Some(Inferences::Supported)) {
                    Some(graphs.unwrap_or(sparkles::access::Graphs::All).supported())
                } else {
                    graphs
                }
            },
            pattern: self.pattern.clone(),
            prefixes: self.prefixes.clone(),
            hide_inferences: self
                .inferences
                .is_none_or(|mode| matches!(mode, Inferences::Hide)),
        }
    }

    fn check(&self) -> Result<()> {
        let what = format!("protection '{}'", self.name);
        if !valid_principal_name(&self.name) {
            bail!("invalid protection name '{}'", self.name);
        }
        if !valid_pattern(&self.dataset) {
            bail!("{what}: invalid dataset pattern '{}'", self.dataset);
        }
        let iri = |x: &str| oxrdf::NamedNode::new(x.replace('*', "x")).is_ok();
        if let Some(ps) = &self.predicates {
            if ps.is_empty() {
                bail!("{what}: an empty predicates list (omit it to cover every predicate)");
            }
            if let Some(x) = ps.iter().find(|x| !iri(x)) {
                bail!(
                    "{what}: invalid predicate '{x}' (expected an absolute IRI, which may contain *)"
                );
            }
        }
        if let Some(cs) = &self.classes {
            if cs.is_empty() {
                bail!("{what}: an empty classes list (omit it to cover every subject)");
            }
            if let Some(x) = cs
                .iter()
                .find(|x| x.contains('*') || oxrdf::NamedNode::new(x.as_str()).is_err())
            {
                bail!("{what}: invalid class '{x}' (expected an absolute IRI)");
            }
        }
        if let Some(gs) = &self.graphs {
            if gs.is_empty() {
                bail!("{what}: an empty graphs list (omit it to cover every graph)");
            }
            if let Some(x) = gs.iter().find(|x| !valid_graph_name(x)) {
                bail!(
                    "{what}: invalid graph '{x}' (expected an absolute IRI, a pattern with *, or \
                     urn:x-arq:DefaultGraph)"
                );
            }
        }
        for (k, v) in &self.prefixes {
            if oxrdf::NamedNode::new(v.as_str()).is_err() {
                bail!("{what}: prefix {k} is not an absolute IRI");
            }
        }
        if let Some(pat) = &self.pattern {
            // the pattern parses, with every attribute of a caller bound
            let caller = sparkles::access::Caller {
                user: Some("u".into()),
                roles: vec!["r".into()],
                groups: vec!["g".into()],
            };
            let p = self.protection();
            let (q, _) = sparkles::access::triples::pattern_query(&p, pat, &caller)
                .context("unreachable: every attribute is bound")?;
            sparkles::sparql::parse_query(&q, None, &[])
                .map_err(|e| anyhow::anyhow!("{what}: the pattern does not parse: {e}"))?;
        }
        Ok(())
    }
}

impl GrantCfg {
    /// The grant, once [`check_restricted`] has accepted it.
    pub fn restricted(&self) -> super::Restricted {
        super::Restricted {
            dataset: self.dataset.clone(),
            level: self.level,
            graphs: self.graphs.clone(),
            endpoints: self.endpoints.as_ref().map(|es| {
                es.iter()
                    .filter_map(|e| super::Endpoint::parse(e))
                    .collect()
            }),
            lifts: self.lifts.clone(),
            branches: self.branches.clone(),
            server_models: self.server_models,
            views: self
                .endpoints
                .iter()
                .flatten()
                .filter_map(|e| view_entry(e))
                .map(str::to_string)
                .collect(),
        }
    }
}

/// The view an endpoint entry `view:{name}` names.
fn view_entry(e: &str) -> Option<&str> {
    e.strip_prefix("view:")
}

/// A graph entry of a grant: the default graph's name, or an absolute IRI that may
/// contain `*`.
fn valid_graph_name(g: &str) -> bool {
    if matches!(g, "default" | sparkles::sparql::ctx::DEFAULT_GRAPH_IRI) || g == "*" {
        return true;
    }
    if g == sparkles::sparql::ctx::UNION_GRAPH_IRI {
        return false;
    }
    // with every `*` replaced, the rest must be an absolute IRI
    oxrdf::NamedNode::new(g.replace('*', "x")).is_ok()
}

/// Validate the restricted grants of a grantee.
fn check_restricted(what: &str, grants: &[GrantCfg], protections: &BTreeSet<&str>) -> Result<()> {
    for g in grants {
        if let Some(x) = g.lifts.iter().find(|x| !protections.contains(x.as_str())) {
            bail!(
                "{what}: the grant on '{}' lifts an unknown protection '{x}'",
                g.dataset
            );
        }
        if !valid_pattern(&g.dataset) {
            bail!("{what}: invalid dataset pattern '{}' in grants", g.dataset);
        }
        if let Some(bs) = &g.branches {
            if bs.is_empty() {
                bail!(
                    "{what}: the grant on '{}' has an empty branches list (omit branches to \
                     cover every branch)",
                    g.dataset
                );
            }
            if let Some(b) = bs.iter().find(|b| {
                *b != "*" && !sparkles::branch::valid_name(&b.replace('*', "x")) && *b != "main"
            }) {
                bail!(
                    "{what}: the grant on '{}' has an invalid branch pattern '{b}'",
                    g.dataset
                );
            }
        }
        // a grant limited to branches alone may administer them
        let branches_only = g.branches.is_some() && g.graphs.is_none() && g.endpoints.is_none();
        if g.level == Level::Admin && !branches_only {
            bail!(
                "{what}: a grant on '{}' cannot be admin (admin covers every graph and \
                 endpoint: grant it under datasets)",
                g.dataset
            );
        }
        if let Some(gs) = &g.graphs {
            if gs.is_empty() {
                bail!(
                    "{what}: the grant on '{}' has an empty graphs list (omit graphs to cover \
                     every graph)",
                    g.dataset
                );
            }
            for x in gs {
                if x == sparkles::sparql::ctx::UNION_GRAPH_IRI {
                    bail!(
                        "{what}: the grant on '{}' names {x}, which is not a graph (list the \
                         graphs, or a pattern such as *)",
                        g.dataset
                    );
                }
                if !valid_graph_name(x) {
                    bail!(
                        "{what}: the grant on '{}' has an invalid graph '{x}' (expected an \
                         absolute IRI, a pattern with *, or urn:x-arq:DefaultGraph)",
                        g.dataset
                    );
                }
            }
        }
        let view_only = g
            .endpoints
            .as_ref()
            .is_some_and(|es| !es.is_empty() && es.iter().all(|e| view_entry(e).is_some()));
        if view_only
            && (g.level != Level::Read
                || g.graphs.is_some()
                || !g.lifts.is_empty()
                || g.server_models)
        {
            bail!(
                "{what}: the grant on '{}' names only views, so it must be a read grant \
                 without graphs, lifts or server_models (it declassifies its views and \
                 opens nothing else)",
                g.dataset
            );
        }
        if let Some(es) = &g.endpoints {
            if es.is_empty() {
                bail!(
                    "{what}: the grant on '{}' has an empty endpoints list (omit endpoints to \
                     cover every endpoint)",
                    g.dataset
                );
            }
            for e in es {
                if let Some(v) = view_entry(e) {
                    if !sparkles::incr::views::valid_name(v) {
                        bail!(
                            "{what}: the grant on '{}' names '{e}', which is not a view name \
                             (view:{{name}} names one view exactly, with letters, digits, '_' \
                             and '-')",
                            g.dataset
                        );
                    }
                    continue;
                }
                if super::Endpoint::parse(e).is_none() {
                    let known: Vec<&str> =
                        super::Endpoint::ALL.iter().map(|e| e.as_str()).collect();
                    bail!(
                        "{what}: the grant on '{}' names an unknown endpoint '{e}' (known: {}, \
                         view:{{name}})",
                        g.dataset,
                        known.join(", ")
                    );
                }
            }
        }
    }
    Ok(())
}

/// Warnings about the restricted grants of a grantee: a restriction that a grant of the
/// same grantee lifts, and a wildcard that leaves the inferred graph out.
fn restricted_warnings(
    what: &str,
    datasets: &BTreeMap<String, Level>,
    grants: &[GrantCfg],
    out: &mut Vec<String>,
) {
    for g in grants {
        // a grant that names a view declassifies it over protections that `datasets`
        // keeps in force, so it has an effect
        let names_views = g
            .endpoints
            .iter()
            .flatten()
            .any(|e| view_entry(e).is_some());
        if g.lifts.is_empty()
            && !g.server_models
            && !names_views
            && datasets
                .iter()
                .any(|(p, l)| *l >= g.level && (p == "*" || p == &g.dataset))
        {
            out.push(format!(
                "{what}: the restricted {} grant on '{}' has no effect, since datasets already \
                 grants it on every graph and endpoint",
                g.level.as_str(),
                g.dataset
            ));
        }
        if let Some(gs) = &g.graphs
            && gs
                .iter()
                .any(|x| x.contains('*') && super::glob(x, super::INFERRED_GRAPH))
            && !gs.iter().any(|x| x == super::INFERRED_GRAPH)
        {
            out.push(format!(
                "{what}: a pattern of the grant on '{}' would match {}, which only an exact \
                 name covers (it holds inferences from every graph)",
                g.dataset,
                super::INFERRED_GRAPH
            ));
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserCfg {
    pub name: String,
    /// argon2id PHC string (`sparkles auth hash`)
    pub password: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub datasets: BTreeMap<String, Level>,
    #[serde(default)]
    pub server: Vec<ServerPerm>,
    #[serde(default)]
    pub grants: Vec<GrantCfg>,
    /// the user's mail address, which an administrator vouches for: the address that
    /// watches on entities mail (spec U12)
    #[serde(default)]
    pub email: Option<String>,
}

impl std::fmt::Debug for UserCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserCfg")
            .field("name", &self.name)
            .field("password", &"<redacted>")
            .field("roles", &self.roles)
            .field("datasets", &self.datasets)
            .field("server", &self.server)
            .field("grants", &self.grants)
            .field("email", &self.email)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenCfg {
    pub name: String,
    /// `sha256:<64 lowercase hex>` of the whole token string
    pub hash: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub datasets: BTreeMap<String, Level>,
    #[serde(default)]
    pub server: Vec<ServerPerm>,
    #[serde(default)]
    pub grants: Vec<GrantCfg>,
    /// RFC 3339
    #[serde(default)]
    pub expires: Option<String>,
}

impl std::fmt::Debug for TokenCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenCfg")
            .field("name", &self.name)
            .field("hash", &"<redacted>")
            .field("roles", &self.roles)
            .field("datasets", &self.datasets)
            .field("server", &self.server)
            .field("grants", &self.grants)
            .field("expires", &self.expires)
            .finish()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorsCfg {
    #[serde(default)]
    pub origins: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerCfg {
    /// the server's external URL (`https://sparql.example.org`): the OIDC redirect URI,
    /// cookie attributes and own origin
    #[serde(default)]
    pub public_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokensPolicyCfg {
    #[serde(default = "default_ttl")]
    pub default_ttl: String,
    #[serde(default = "max_ttl")]
    pub max_ttl: String,
    /// unexpired minted tokens per owner at most
    #[serde(default = "max_active_per_owner")]
    pub max_active_per_owner: usize,
    /// tokens an owner may mint: `N/s|min|h|d[,burst=N]`, or `off`
    #[serde(default = "mint_rate")]
    pub mint_rate: String,
}

impl Default for TokensPolicyCfg {
    fn default() -> Self {
        TokensPolicyCfg {
            default_ttl: default_ttl(),
            max_ttl: max_ttl(),
            max_active_per_owner: max_active_per_owner(),
            mint_rate: mint_rate(),
        }
    }
}

fn max_active_per_owner() -> usize {
    100
}
fn mint_rate() -> String {
    "60/h".into()
}

/// `tokens_policy.mint_rate`: a rate with an optional burst, or `off`.
pub fn parse_mint_rate(s: &str) -> Result<crate::ratelimit::Limit> {
    let l = crate::ratelimit::Limit::parse(s)
        .map_err(|e| anyhow::anyhow!("tokens_policy.mint_rate: {e}"))?;
    if l.concurrency.is_some() || l.client_concurrency.is_some() || l.failure_cost.is_some() {
        bail!("tokens_policy.mint_rate: expected N/s, N/min, N/h or N/d [,burst=N] or off");
    }
    Ok(l)
}

fn default_ttl() -> String {
    "30d".into()
}
fn max_ttl() -> String {
    "90d".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcCfg {
    pub issuer: String,
    pub client_id: String,
    /// a file holding the client secret; absent for a public client (PKCE only)
    #[serde(default)]
    pub client_secret_file: Option<String>,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    /// `email`, `preferred_username` or `sub`
    #[serde(default = "default_name_claim")]
    pub name_claim: String,
    #[serde(default = "default_groups_claim")]
    pub groups_claim: String,
    #[serde(default = "default_display_name")]
    pub display_name: String,
    #[serde(default = "default_algorithms")]
    pub algorithms: Vec<String>,
    /// The audience (or audiences) of the provider's access tokens that the API accepts
    /// as `Authorization: Bearer`; absent: none are accepted
    #[serde(default, deserialize_with = "one_or_many")]
    pub api_audience: Vec<String>,
    /// scopes an API access token must all grant (`scope` or `scp`)
    #[serde(default)]
    pub api_scopes: Vec<String>,
    /// the claim that names the account of an access token (default: `name_claim`);
    /// `client_id` or `azp` name the client of a client-credentials grant
    #[serde(default)]
    pub api_name_claim: Option<String>,
    /// how old the provider's keys may get while it cannot be reached; older keys verify
    /// nothing
    #[serde(default = "default_jwks_max_stale_age")]
    pub jwks_max_stale_age: String,
}

impl OidcCfg {
    /// The claim that names the account of an API access token.
    pub fn api_name_claim(&self) -> &str {
        self.api_name_claim.as_deref().unwrap_or(&self.name_claim)
    }
}

/// A string or a list of strings.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

/// Cloudflare Access: the signed assertion its edge adds to every request
/// (`Cf-Access-Jwt-Assertion`), verified against the team's keys.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudflareAccessCfg {
    /// `https://<team>.cloudflareaccess.com`
    pub team_domain: String,
    /// the Access application's AUD tag (or tags)
    #[serde(deserialize_with = "one_or_many")]
    pub audience: Vec<String>,
    /// a claim of the assertion that lists the user's groups; absent: no groups
    #[serde(default)]
    pub groups_claim: Option<String>,
    /// as `oidc.jwks_max_stale_age`, for the team's keys
    #[serde(default = "default_jwks_max_stale_age")]
    pub jwks_max_stale_age: String,
}

fn default_jwks_max_stale_age() -> String {
    "24h".into()
}
/// The `jwks_max_stale_age` of `[oidc]` or `[cloudflare_access]`.
pub fn jwks_max_stale_age(s: &str) -> Result<std::time::Duration> {
    let secs = parse_duration(s)?;
    Ok(std::time::Duration::from_secs(secs.unsigned_abs()))
}
fn default_scopes() -> Vec<String> {
    vec!["openid".into(), "profile".into(), "email".into()]
}
fn default_name_claim() -> String {
    "email".into()
}
fn default_groups_claim() -> String {
    "groups".into()
}
fn default_display_name() -> String {
    "single sign-on".into()
}
fn default_algorithms() -> Vec<String> {
    vec!["RS256".into(), "ES256".into()]
}

/// Admission and role mapping of OIDC, proxy and certificate identities.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalCfg {
    #[serde(default)]
    pub allowed_users: Vec<String>,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub default_roles: Vec<String>,
    #[serde(default)]
    pub group_roles: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub user_roles: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCfg {
    /// the longest a session lasts, used or not
    #[serde(default = "session_ttl")]
    pub ttl: String,
    /// a session not used for this long ends (sliding); absent: only `ttl` ends it
    #[serde(default)]
    pub idle_timeout: Option<String>,
    /// default `<data>/auth/session.key`, created on first start
    #[serde(default)]
    pub key_file: Option<String>,
    /// whether the UI's login page may exchange an API token for a session; off unless
    /// set, so that a leaked token cannot open the UI
    #[serde(default)]
    pub token_login: bool,
}

impl Default for SessionCfg {
    fn default() -> Self {
        SessionCfg {
            ttl: session_ttl(),
            idle_timeout: None,
            key_file: None,
            token_login: false,
        }
    }
}

fn session_ttl() -> String {
    "12h".into()
}

/// Trusted-header authentication behind a forward-auth proxy.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyCfg {
    /// `oauth2-proxy`, `authelia`, `tailscale` or `cloudflare-access`
    #[serde(default)]
    pub preset: Option<String>,
    /// CIDRs of the proxy, and `unix` for the Unix socket
    pub trusted: Vec<String>,
    #[serde(default)]
    pub user_header: Option<String>,
    #[serde(default)]
    pub email_header: Option<String>,
    #[serde(default)]
    pub groups_header: Option<String>,
    #[serde(default = "default_separator")]
    pub groups_separator: String,
    /// `user` or `email`: which header names the principal
    #[serde(default = "default_name_from")]
    pub name_from: String,
    #[serde(default)]
    pub logout_url: Option<String>,
    /// a header in which the proxy passes a mail address it verified, which watches on
    /// entities mail (spec U12); without it, no proxy account has a verified address
    #[serde(default)]
    pub verified_email_header: Option<String>,
}

fn default_separator() -> String {
    ",".into()
}
fn default_name_from() -> String {
    "user".into()
}

/// Header names of a proxy preset: user, email, groups.
pub fn proxy_preset(name: &str) -> Option<(&'static str, &'static str, Option<&'static str>)> {
    Some(match name {
        "oauth2-proxy" => (
            "X-Forwarded-User",
            "X-Forwarded-Email",
            Some("X-Forwarded-Groups"),
        ),
        "authelia" => ("Remote-User", "Remote-Email", Some("Remote-Groups")),
        "tailscale" => ("Tailscale-User-Login", "Tailscale-User-Login", None),
        "cloudflare-access" => (
            "Cf-Access-Authenticated-User-Email",
            "Cf-Access-Authenticated-User-Email",
            None,
        ),
        _ => return None,
    })
}

/// Principals from the client certificates that `--tls-client-ca` verifies.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsCfg {
    /// the parts of a client certificate that can name its principal, in order
    pub principal: Vec<String>,
    #[serde(default)]
    pub required_ekus: Vec<String>,
    #[serde(default)]
    pub required_policies: Vec<String>,
    /// certificate names that have a configured user's grants
    #[serde(default)]
    pub client_users: Vec<ClientUserCfg>,
}

/// One `[[tls.client_users]]` entry.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientUserCfg {
    /// the principal's name, as `tls.principal` reads it from the certificate
    pub name: String,
    /// a name of `[[users]]`
    pub user: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    pub version: u32,
    #[serde(default = "default_realm")]
    pub realm: String,
    #[serde(default)]
    pub server: ServerCfg,
    #[serde(default)]
    pub anonymous: GrantsCfg,
    #[serde(default)]
    pub roles: BTreeMap<String, GrantsCfg>,
    #[serde(default)]
    pub users: Vec<UserCfg>,
    #[serde(default)]
    pub tokens: Vec<TokenCfg>,
    #[serde(default)]
    pub tokens_policy: TokensPolicyCfg,
    #[serde(default)]
    pub oidc: Option<OidcCfg>,
    #[serde(default)]
    pub external: ExternalCfg,
    #[serde(default)]
    pub session: SessionCfg,
    #[serde(default)]
    pub proxy: Option<ProxyCfg>,
    #[serde(default)]
    pub cloudflare_access: Option<CloudflareAccessCfg>,
    /// client certificates as principals
    #[serde(default)]
    pub tls: Option<TlsCfg>,
    #[serde(default)]
    pub cors: CorsCfg,
    #[serde(default)]
    pub protections: Vec<ProtectionCfg>,
    #[serde(default)]
    pub protection_limits: ProtectionLimitsCfg,
}

fn default_realm() -> String {
    "sparkles".into()
}

/// OWASP's minimum argon2id parameters (m in KiB).
pub const OWASP_M: u32 = 19456;
pub const OWASP_T: u32 = 2;
pub const OWASP_P: u32 = 1;

/// User, token and role names: `[A-Za-z0-9_.@-]{1,64}`.
pub fn valid_principal_name(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

/// A dataset pattern: a dataset name that may contain `*`.
pub fn valid_pattern(p: &str) -> bool {
    p == "*" || crate::state::valid_name(&p.replace('*', "x")) && !p.starts_with('.')
}

/// Parse an RFC 3339 timestamp into Unix seconds.
pub fn parse_rfc3339(s: &str) -> Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(s)
        .with_context(|| format!("invalid RFC 3339 timestamp '{s}'"))?
        .timestamp())
}

/// A duration of at least a second, such as `90s`, `30m`, `12h` or `7d` (see
/// [`sparkles::duration::parse_duration`]), in whole seconds.
pub fn parse_duration(s: &str) -> Result<i64> {
    let s = s.trim();
    let d = sparkles::duration::parse_duration(s)
        .filter(|d| d.as_secs() > 0)
        .with_context(|| format!("invalid duration '{s}' (expected <n>s, <n>m, <n>h or <n>d)"))?;
    i64::try_from(d.as_secs()).with_context(|| format!("duration '{s}' is too long"))
}

/// The external HTTP(S) deployment base, including an optional ingress prefix.
pub fn check_public_url(u: &str) -> Result<()> {
    use crate::config::instances::{base_url, check_web_path};
    let base = base_url(u, false).context("invalid server.public_url")?;
    check_web_path(&reqwest::Url::parse(&base)?).context("invalid server.public_url")
}

/// `sha256:<64 lowercase hex>` → the digest.
pub fn parse_token_hash(h: &str) -> Option<[u8; 32]> {
    let hex = h.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// argon2 parameters `(m, t, p)` of a PHC string, if it is argon2id.
pub fn argon2id_params(phc: &str) -> Option<(u32, u32, u32)> {
    let rest = phc.strip_prefix("$argon2id$")?;
    let mut parts = rest.split('$');
    let first = parts.next()?;
    let params = if first.starts_with("v=") {
        parts.next()?
    } else {
        first
    };
    let (mut m, mut t, mut p) = (None, None, None);
    for kv in params.split(',') {
        let (k, v) = kv.split_once('=')?;
        let v: u32 = v.parse().ok()?;
        match k {
            "m" => m = Some(v),
            "t" => t = Some(v),
            "p" => p = Some(v),
            _ => {}
        }
    }
    Some((m?, t?, p?))
}

fn check_grants(
    what: &str,
    datasets: &BTreeMap<String, Level>,
    roles: &[String],
    known_roles: &BTreeMap<String, GrantsCfg>,
) -> Result<()> {
    for pat in datasets.keys() {
        if !valid_pattern(pat) {
            bail!("{what}: invalid dataset pattern '{pat}'");
        }
    }
    for r in roles {
        if !known_roles.contains_key(r) {
            bail!("{what}: unknown role '{r}'");
        }
    }
    Ok(())
}

impl FileConfig {
    /// Parse (errors carry the line and column) and validate.
    pub fn parse(text: &str) -> Result<FileConfig> {
        let cfg: FileConfig = toml::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Read and parse `path`; the returned warnings include the file mode check.
    pub fn load(path: &Path) -> Result<(FileConfig, Vec<String>)> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the auth configuration {}", path.display()))?;
        let cfg = FileConfig::parse(&text)
            .with_context(|| format!("invalid auth configuration {}", path.display()))?;
        let warnings = cfg.warnings();
        #[cfg(unix)]
        let warnings = {
            let mut warnings = warnings;
            use std::os::unix::fs::PermissionsExt;
            if let Ok(m) = std::fs::metadata(path)
                && m.permissions().mode() & 0o037 != 0
            {
                warnings.push(format!(
                    "{} has unsafe permissions (mode {:o}), use 0600 or 0640",
                    path.display(),
                    m.permissions().mode() & 0o777
                ));
            }
            warnings
        };
        Ok((cfg, warnings))
    }

    fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("version must be 1");
        }
        if self.realm.is_empty() || self.realm.contains(['"', '\\']) || !self.realm.is_ascii() {
            bail!("realm must be printable ASCII without quotes or backslashes");
        }
        for name in self.roles.keys() {
            if !valid_principal_name(name) {
                bail!("invalid role name '{name}'");
            }
        }
        let mut prot = BTreeSet::new();
        for p in &self.protections {
            p.check()?;
            if !prot.insert(p.name.as_str()) {
                bail!("duplicate protection '{}'", p.name);
            }
        }
        if self.protection_limits.max_hidden_quads == 0
            || self.protection_limits.max_pattern_rows == 0
        {
            bail!("protection_limits must be at least 1");
        }
        check_grants("[anonymous]", &self.anonymous.datasets, &[], &self.roles)?;
        check_restricted("[anonymous]", &self.anonymous.grants, &prot)?;
        for (name, r) in &self.roles {
            check_grants(&format!("role {name}"), &r.datasets, &[], &self.roles)?;
            check_restricted(&format!("role {name}"), &r.grants, &prot)?;
        }
        let mut names = BTreeSet::new();
        for u in &self.users {
            if !valid_principal_name(&u.name) {
                bail!("invalid user name '{}'", u.name);
            }
            if !names.insert(u.name.as_str()) {
                bail!("duplicate user '{}'", u.name);
            }
            if let Some(e) = &u.email {
                crate::notify::config::check_address(e)
                    .map_err(|m| anyhow::anyhow!("user {}: email: {m}", u.name))?;
            }
            if argon2id_params(&u.password).is_none() {
                bail!(
                    "user {}: password must be an argon2id PHC string ($argon2id$…, see `sparkles auth hash`)",
                    u.name
                );
            }
            check_grants(
                &format!("user {}", u.name),
                &u.datasets,
                &u.roles,
                &self.roles,
            )?;
            check_restricted(&format!("user {}", u.name), &u.grants, &prot)?;
        }
        let mut names = BTreeSet::new();
        let mut hashes = BTreeSet::new();
        for t in &self.tokens {
            if !valid_principal_name(&t.name) {
                bail!("invalid token name '{}'", t.name);
            }
            if !names.insert(t.name.as_str()) {
                bail!("duplicate token '{}'", t.name);
            }
            if parse_token_hash(&t.hash).is_none() {
                bail!(
                    "token {}: hash must be sha256: followed by 64 lowercase hex characters",
                    t.name
                );
            }
            if !hashes.insert(t.hash.as_str()) {
                bail!("token {}: duplicate hash", t.name);
            }
            if let Some(e) = &t.expires {
                parse_rfc3339(e).with_context(|| format!("token {}: expires", t.name))?;
            }
            check_grants(
                &format!("token {}", t.name),
                &t.datasets,
                &t.roles,
                &self.roles,
            )?;
            check_restricted(&format!("token {}", t.name), &t.grants, &prot)?;
        }
        for o in &self.cors.origins {
            if !crate::exposure::valid_origin(o) {
                bail!("cors.origins: '{o}' is not scheme://host[:port]");
            }
        }
        if let Some(u) = &self.server.public_url {
            check_public_url(u)?;
        }
        let dflt =
            parse_duration(&self.tokens_policy.default_ttl).context("tokens_policy.default_ttl")?;
        let max = parse_duration(&self.tokens_policy.max_ttl).context("tokens_policy.max_ttl")?;
        if max < dflt {
            bail!("tokens_policy.max_ttl must be at least default_ttl");
        }
        if self.tokens_policy.max_active_per_owner == 0 {
            bail!("tokens_policy.max_active_per_owner must be at least 1");
        }
        parse_mint_rate(&self.tokens_policy.mint_rate)?;
        let ttl = parse_duration(&self.session.ttl).context("session.ttl")?;
        if let Some(idle) = &self.session.idle_timeout {
            let idle = parse_duration(idle).context("session.idle_timeout")?;
            if idle > ttl {
                bail!("session.idle_timeout must not exceed session.ttl");
            }
        }
        let ext = &self.external;
        for r in ext
            .default_roles
            .iter()
            .chain(ext.group_roles.values().flatten())
            .chain(ext.user_roles.values().flatten())
        {
            if !self.roles.contains_key(r) {
                bail!("[external]: unknown role '{r}'");
            }
        }
        if let Some(o) = &self.oidc {
            if self.server.public_url.is_none() {
                bail!("[oidc] requires server.public_url");
            }
            super::oidc::check_url("oidc.issuer", &o.issuer)?;
            if o.client_id.is_empty() {
                bail!("oidc.client_id is empty");
            }
            if !matches!(
                o.name_claim.as_str(),
                "email" | "preferred_username" | "sub"
            ) {
                bail!("oidc.name_claim must be email, preferred_username or sub");
            }
            if !o.scopes.iter().any(|s| s == "openid") {
                bail!("oidc.scopes must include openid");
            }
            for a in &o.algorithms {
                super::oidc::parse_algorithm(a)?;
            }
            jwks_max_stale_age(&o.jwks_max_stale_age).context("oidc.jwks_max_stale_age")?;
            if o.api_audience.iter().any(|a| a.is_empty()) {
                bail!("oidc.api_audience has an empty audience");
            }
            if !o.api_scopes.is_empty() && o.api_audience.is_empty() {
                bail!("oidc.api_scopes needs oidc.api_audience");
            }
            if let Some(c) = &o.api_name_claim
                && !matches!(
                    c.as_str(),
                    "email" | "preferred_username" | "sub" | "client_id" | "azp"
                )
            {
                bail!(
                    "oidc.api_name_claim must be email, preferred_username, sub, client_id or azp"
                );
            }
        }
        if let Some(c) = &self.cloudflare_access {
            jwks_max_stale_age(&c.jwks_max_stale_age)
                .context("cloudflare_access.jwks_max_stale_age")?;
            // Access team domains are origins, never path-prefixed deployments.
            if check_public_url(&c.team_domain).is_err()
                || reqwest::Url::parse(&c.team_domain)?.path() != "/"
            {
                bail!("cloudflare_access.team_domain must be https://<team>.cloudflareaccess.com");
            }
            if c.audience.is_empty() || c.audience.iter().any(|a| a.is_empty()) {
                bail!("cloudflare_access.audience needs the application's AUD tag");
            }
            if self
                .proxy
                .as_ref()
                .is_some_and(|p| p.preset.as_deref() == Some("cloudflare-access"))
            {
                bail!(
                    "[cloudflare_access] verifies Access's signed assertion: drop the \
                     cloudflare-access proxy preset, which trusts its unsigned email header"
                );
            }
        }
        if let Some(p) = &self.proxy {
            if let Some(preset) = &p.preset
                && proxy_preset(preset).is_none()
            {
                bail!(
                    "proxy.preset '{preset}' is not one of oauth2-proxy, authelia, tailscale, cloudflare-access"
                );
            }
            if p.user_header.is_none() && p.preset.is_none() {
                bail!("[proxy] needs user_header or a preset");
            }
            if p.trusted.is_empty() {
                bail!("proxy.trusted is empty");
            }
            for t in &p.trusted {
                if t == "unix" {
                    continue;
                }
                let net: ipnet::IpNet = t
                    .parse()
                    .or_else(|_| t.parse::<std::net::IpAddr>().map(ipnet::IpNet::from))
                    .map_err(|_| anyhow::anyhow!("proxy.trusted: '{t}' is not a CIDR"))?;
                if net.prefix_len() == 0 {
                    bail!("proxy.trusted: '{t}' would trust every address");
                }
            }
            if !matches!(p.name_from.as_str(), "user" | "email") {
                bail!("proxy.name_from must be user or email");
            }
            if p.groups_separator.is_empty() {
                bail!("proxy.groups_separator is empty");
            }
            if let Some(h) = &p.verified_email_header
                && axum::http::HeaderName::from_bytes(h.as_bytes()).is_err()
            {
                bail!("proxy.verified_email_header: '{h}' is not a header name");
            }
        }
        if let Some(t) = &self.tls {
            let policy = super::cert::CertPolicy::from_config(t)?;
            for user in policy.users.values() {
                if !self.users.iter().any(|u| u.name == *user) {
                    bail!("tls.client_users: no user '{user}' is configured");
                }
            }
        }
        Ok(())
    }

    /// Problems worth a WARN that do not stop the server.
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        let lifted: BTreeSet<&str> = self
            .anonymous
            .grants
            .iter()
            .chain(self.roles.values().flat_map(|r| &r.grants))
            .chain(self.users.iter().flat_map(|u| &u.grants))
            .chain(self.tokens.iter().flat_map(|t| &t.grants))
            .flat_map(|g| &g.lifts)
            .map(String::as_str)
            .collect();
        for p in &self.protections {
            if !lifted.contains(p.name.as_str()) {
                w.push(format!(
                    "protection '{}' is lifted by no grant: only admins see its triples",
                    p.name
                ));
            }
        }
        for u in &self.users {
            if let Some((m, t, p)) = argon2id_params(&u.password)
                && (m < OWASP_M || t < OWASP_T || p < OWASP_P)
            {
                w.push(format!(
                    "user {}: argon2 parameters m={m},t={t},p={p} are below the OWASP minimum m={OWASP_M},t={OWASP_T},p={OWASP_P}",
                    u.name
                ));
            }
            if u.datasets.is_empty()
                && u.server.is_empty()
                && u.roles.is_empty()
                && u.grants.is_empty()
            {
                w.push(format!("user {} has no grants", u.name));
            }
            restricted_warnings(&format!("user {}", u.name), &u.datasets, &u.grants, &mut w);
        }
        for t in &self.tokens {
            if t.datasets.is_empty()
                && t.server.is_empty()
                && t.roles.is_empty()
                && t.grants.is_empty()
            {
                w.push(format!("token {} has no grants", t.name));
            }
            restricted_warnings(&format!("token {}", t.name), &t.datasets, &t.grants, &mut w);
        }
        for (name, r) in &self.roles {
            restricted_warnings(&format!("role {name}"), &r.datasets, &r.grants, &mut w);
        }
        restricted_warnings(
            "[anonymous]",
            &self.anonymous.datasets,
            &self.anonymous.grants,
            &mut w,
        );
        if self.anonymous.datasets.values().any(|l| *l > Level::Read)
            || self.anonymous.grants.iter().any(|g| g.level > Level::Read)
            || !self.anonymous.server.is_empty()
        {
            w.push("anonymous holds write, admin or a server permission".into());
        }
        let ext = &self.external;
        if let Some(o) = &self.oidc
            && o.api_audience.contains(&o.client_id)
        {
            w.push(
                "oidc.api_audience includes the client_id: access tokens should name the API \
                 as their audience, distinct from the UI client's ID tokens"
                    .into(),
            );
        }
        if self.tls.is_some()
            && ext.allowed_users.is_empty()
            && ext.allowed_groups.is_empty()
            && !ext.default_roles.is_empty()
        {
            w.push(format!(
                "every client certificate that passes [tls] gets the roles {:?}",
                ext.default_roles
            ));
        }
        if (self.oidc.is_some() || self.proxy.is_some() || self.cloudflare_access.is_some())
            && ext.allowed_users.is_empty()
            && ext.allowed_groups.is_empty()
            && !ext.default_roles.is_empty()
        {
            w.push(format!(
                "every account at the identity provider or proxy gets the roles {:?}",
                ext.default_roles
            ));
        }
        if let Some(p) = &self.proxy {
            for t in &p.trusted {
                if let Ok(net) = t.parse::<ipnet::IpNet>()
                    && net.prefix_len() < net.max_prefix_len()
                {
                    let header = p.user_header.clone().unwrap_or_else(|| {
                        p.preset
                            .as_deref()
                            .and_then(proxy_preset)
                            .map_or("the user header", |x| x.0)
                            .to_string()
                    });
                    w.push(format!("every host in {t} can set {header}"));
                }
            }
        }
        w
    }

    /// `3 users, 2 tokens, 1 role, anonymous: public=read`
    pub fn summary(&self) -> String {
        let plural = |n: usize, s: &str| format!("{n} {s}{}", if n == 1 { "" } else { "s" });
        let anon: Vec<String> = self
            .anonymous
            .datasets
            .iter()
            .map(|(k, v)| format!("{k}={}", v.as_str()))
            .chain(self.anonymous.server.iter().map(|s| s.as_str().to_string()))
            .collect();
        format!(
            "{}, {}, {}, anonymous: {}",
            plural(self.users.len(), "user"),
            plural(self.tokens.len(), "token"),
            plural(self.roles.len(), "role"),
            if anon.is_empty() {
                "none".to_string()
            } else {
                anon.join(", ")
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_url_accepts_only_safe_deployment_prefixes() {
        assert!(check_public_url("https://qa.example.org/team/graphs/").is_ok());
        for url in [
            "http://qa.example.org/graphs",
            "https://qa.example.org/team/ui/graphs",
            "https://qa.example.org/team/%75i/graphs",
            "https://qa.example.org/team/%2e%2e",
            "https://qa.example.org/team%2fgraphs",
            "https://qa.example.org/graphs%3bpassword=SECRET",
            "https://qa.example.org/graphs#SECRET",
            "https://user:SECRET@qa.example.org/graphs",
        ] {
            let error = check_public_url(url).unwrap_err();
            assert!(!format!("{error:#}").contains("SECRET"));
        }
        assert!(
            FileConfig::parse(
                r#"version = 1
[cloudflare_access]
team_domain = "https://example.cloudflareaccess.com/graphs"
audience = ["test"]
"#
            )
            .is_err()
        );
    }

    const HASH: &str = "sha256:6b3a55e0261b0304143f805a24924d0c1c44524821305f31d9277843b8a10f4e";

    #[cfg(unix)]
    #[test]
    fn auth_permissions_allow_group_read_without_a_warning() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.toml");
        std::fs::write(&path, "version = 1").unwrap();
        for mode in [0o440, 0o640, 0o660, 0o644] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let (_, warnings) = FileConfig::load(&path).unwrap();
            assert_eq!(
                warnings.iter().any(|w| w.contains("unsafe permissions")),
                matches!(mode, 0o660 | 0o644)
            );
        }
    }

    #[test]
    fn inference_modes_default_to_hide_and_reject_legacy_flag() {
        for (value, hide, supported) in [
            ("", true, false),
            ("inferences = 'hide'", true, false),
            ("inferences = 'show'", false, false),
            ("inferences = 'supported'", false, true),
        ] {
            let text = format!(
                "version = 1\n[[protections]]\nname = 'private'\ndataset = 'ds'\npredicates = ['urn:p']\n{value}"
            );
            let cfg = FileConfig::parse(&text).unwrap();
            let p = cfg.protections[0].protection();
            assert_eq!(p.hide_inferences, hide);
            assert_eq!(
                matches!(p.graphs, Some(sparkles::access::Graphs::Only(g)) if g.supported_inferences),
                supported
            );
        }
        let legacy = "version = 1\n[[protections]]\nname = 'private'\ndataset = 'ds'\npredicates = ['urn:p']\nhide_inferences = false";
        assert!(FileConfig::parse(legacy).is_err());
    }

    #[test]
    fn parses_the_example() {
        let cfg = FileConfig::parse(&format!(
            r#"
version = 1
[anonymous]
datasets = {{ public = "read" }}
[roles.wiki-editors]
datasets = {{ wiki = "write", "wiki-*" = "write" }}
[[users]]
name = "alice"
password = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA"
server = ["server-admin"]
[[users]]
name = "bob"
password = "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA"
roles = ["wiki-editors"]
[[tokens]]
name = "etl"
hash = "{HASH}"
datasets = {{ wiki = "write" }}
expires = "2027-06-30T00:00:00Z"
[cors]
origins = ["https://yasgui.example.org"]
"#
        ))
        .unwrap();
        assert_eq!(cfg.users.len(), 2);
        assert_eq!(cfg.realm, "sparkles");
        let w = cfg.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("bob"));
        assert_eq!(
            cfg.summary(),
            "2 users, 1 token, 1 role, anonymous: public=read"
        );
    }

    #[test]
    fn errors_name_the_key_and_position() {
        let e = FileConfig::parse("version = 1\n[[users]]\nname = \"x\"\ndataset = {}\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("dataset"), "{e}");
        assert!(e.contains("line 4"), "{e}");
        let bad = |t: &str| FileConfig::parse(t).unwrap_err().to_string();
        assert!(bad("version = 2").contains("version"));
        assert!(bad("version = 1\n[[users]]\nname = \"a:b\"\npassword = \"$argon2id$v=19$m=8,t=1,p=1$x$y\"").contains("user name"));
        assert!(
            bad("version = 1\n[[users]]\nname = \"a\"\npassword = \"plain\"").contains("argon2id")
        );
        assert!(
            bad("version = 1\n[[users]]\nname = \"a\"\npassword = \"$argon2id$v=19$m=8,t=1,p=1$x$y\"\nroles = [\"nope\"]")
                .contains("unknown role")
        );
        assert!(
            bad("version = 1\n[[tokens]]\nname = \"a\"\nhash = \"sha256:AB\"").contains("hash")
        );
        assert!(
            bad("version = 1\n[anonymous]\ndatasets = { \"a/b\" = \"read\" }").contains("pattern")
        );
        assert!(bad("version = 1\n[anonymous]\ndatasets = { a = \"owner\" }").contains("owner"));
        assert!(bad("version = 1\n[anonymous]\nserver = [\"root\"]").contains("root"));
        assert!(bad("version = 1\n[cors]\norigins = [\"*\"]").contains("cors"));
        assert!(
            bad("version = 1\n[cors]\norigins = [\"https://a.example/path\"]").contains("cors")
        );
        assert!(
            bad(&format!(
                "version = 1\n[[tokens]]\nname = \"a\"\nhash = \"{HASH}\"\nexpires = \"tomorrow\""
            ))
            .contains("expires")
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(
            argon2id_params("$argon2id$v=19$m=19456,t=2,p=1$abc$def"),
            Some((19456, 2, 1))
        );
        assert_eq!(
            argon2id_params("$argon2i$v=19$m=19456,t=2,p=1$abc$def"),
            None
        );
        assert!(parse_token_hash(HASH).is_some());
        assert!(parse_token_hash(&HASH.to_uppercase()).is_none());
        assert!(valid_pattern("*"));
        assert!(valid_pattern("team-*"));
        assert!(valid_pattern("a*b*"));
        assert!(!valid_pattern("a b"));
        assert!(!valid_pattern(""));
        assert!(crate::exposure::valid_origin("http://localhost:5173"));
        assert!(!crate::exposure::valid_origin("localhost:5173"));
    }
}
