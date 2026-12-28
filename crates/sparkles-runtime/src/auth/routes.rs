//! The route table and the authorization middleware.

use super::{Endpoint, Level, Principal, Scheme, ServerPerm};
use crate::state::AppState;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::sync::Arc;

/// What a route requires of its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// no check (invalid credentials are still rejected)
    Public,
    /// any caller, anonymous included
    Caller,
    /// any principal except anonymous
    Authed,
    /// a session or proxy principal (a person in a browser)
    Interactive,
    /// that level on the route's `{ds}`
    Dataset(Level),
    Server(ServerPerm),
}

/// Every route template of the router with the methods it serves. A router test checks
/// that each registered template is listed; [`need`] answers `server-admin` for any
/// template it does not know (fail closed).
#[doc(hidden)]
pub const ROUTES: &[(&str, &[&str])] = &[
    ("/", &["GET"]),
    ("/ui", &["GET"]),
    ("/ui/", &["GET"]),
    ("/ui/{*path}", &["GET"]),
    ("/$/ping", &["GET", "POST"]),
    ("/$/whoami", &["GET"]),
    // RFC 9728 metadata of `/mcp` as an OAuth protected resource
    ("/.well-known/oauth-protected-resource", &["GET"]),
    ("/.well-known/oauth-protected-resource/mcp", &["GET"]),
    // the OpenAPI description (`openapi`)
    ("/api/v1/openapi.json", &["GET"]),
    ("/api/v1/openapi.yaml", &["GET"]),
    ("/$/skos/shapes", &["GET"]),
    ("/$/server", &["GET", "POST"]),
    ("/$/status", &["GET", "POST"]),
    ("/$/metrics", &["GET"]),
    ("/$/server/memory", &["GET"]),
    ("/$/ready", &["GET"]),
    ("/$/ready/{ds}", &["GET"]),
    ("/$/health/primary", &["GET"]),
    ("/$/health/replica", &["GET"]),
    ("/$/health/read", &["GET"]),
    ("/api/v1/datasets/{ds}/replication", &["GET"]),
    ("/api/v1/datasets/{ds}/replication/commits", &["GET"]),
    ("/api/v1/datasets/{ds}/replication/captures", &["POST"]),
    (
        "/api/v1/datasets/{ds}/replication/captures/{id}",
        &["GET", "DELETE"],
    ),
    (
        "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}",
        &["GET"],
    ),
    ("/api/v1/datasets/{ds}/settings/replication", &["GET"]),
    ("/api/v1/datasets/{ds}/replication/promote", &["POST"]),
    ("/api/v1/datasets/{ds}/replication/demote", &["POST"]),
    ("/api/v1/datasets/{ds}/replication/follow", &["POST"]),
    ("/api/v1/datasets/{ds}/replication/pause", &["POST"]),
    ("/api/v1/datasets/{ds}/replication/resume", &["POST"]),
    ("/api/v1/datasets/{ds}/replication/reseed", &["POST"]),
    ("/$/datasets", &["GET", "POST"]),
    // POST: Fuseki's `?state=offline|active`
    ("/$/datasets/{ds}", &["GET", "POST", "DELETE"]),
    ("/$/datasets/{ds}/clone", &["POST"]),
    ("/$/export/{ds}", &["GET"]),
    ("/$/datasets/{ds}/rename", &["POST"]),
    ("/$/stats/{ds}", &["GET", "POST"]),
    // Fuseki's routes (`http/fuseki.rs`)
    ("/$/stats", &["GET", "POST"]),
    ("/$/backups-list", &["GET", "POST"]),
    ("/$/validate/query", &["GET", "POST"]),
    ("/$/validate/update", &["GET", "POST"]),
    ("/$/validate/iri", &["GET", "POST"]),
    ("/$/validate/data", &["GET", "POST"]),
    ("/$/validate/langtag", &["GET", "POST"]),
    ("/$/schema/{ds}", &["GET"]),
    ("/$/schema/{ds}/classes", &["GET"]),
    ("/$/schema/{ds}/predicates", &["GET"]),
    ("/$/schema/{ds}/shapes", &["GET"]),
    ("/$/schema/{ds}/constraints", &["GET"]),
    ("/$/schema/{ds}/profiles", &["GET"]),
    ("/$/schema/{ds}/diff", &["GET"]),
    ("/$/ontology/{ds}", &["GET"]),
    ("/$/ontology/{ds}/axioms", &["GET", "POST"]),
    ("/$/ontology/{ds}/entities", &["GET"]),
    ("/$/ontology/{ds}/entity", &["GET", "DELETE"]),
    ("/$/ontology/{ds}/check", &["POST"]),
    ("/$/ontology/{ds}/classify", &["POST"]),
    ("/$/ontology/{ds}/guards", &["POST"]),
    ("/$/ontology/{ds}/module", &["POST"]),
    ("/$/ontology/{ds}/parse", &["POST"]),
    ("/$/ontology/{ds}/dl-query", &["POST"]),
    ("/$/ontology/{ds}/diff", &["GET"]),
    ("/$/ontology/{ds}/iri-policy", &["GET"]),
    ("/$/ontology/{ds}/search", &["GET"]),
    ("/$/ontology/{ds}/hierarchy", &["GET"]),
    ("/$/ontology/{ds}/individuals", &["GET"]),
    ("/$/ontology/{ds}/classification", &["GET"]),
    ("/$/ontology/{ds}/term", &["GET"]),
    // automatic classification (F24, item 589): read with read, changed with admin
    ("/$/ontology/{ds}/auto", &["GET", "PUT", "DELETE"]),
    // the import map and the import actions (U12): read with read, changed with admin
    ("/$/ontology/{ds}/imports", &["GET", "PATCH"]),
    ("/$/ontology/{ds}/imports/catalog", &["POST"]),
    ("/$/ontology/{ds}/imports/fetch", &["POST"]),
    // pattern-based axiom generation (U12): preview reads, apply writes
    ("/$/ontology/{ds}/patterns/preview", &["POST"]),
    ("/$/ontology/{ds}/patterns/apply", &["POST"]),
    // real-time co-editing presence and SSE stream (U12, item 629)
    (
        "/$/ontology/{ds}/coedit/presence",
        &["GET", "POST", "DELETE"],
    ),
    ("/$/ontology/{ds}/coedit/stream", &["GET"]),
    ("/$/graph/{ds}/groups", &["POST"]),
    ("/$/graph/{ds}/facets", &["POST"]),
    // editing forms (U02): the check and the save check write on the branch they name
    ("/$/forms/{ds}", &["GET"]),
    ("/$/forms/{ds}/check", &["POST"]),
    ("/$/forms/{ds}/save", &["POST"]),
    ("/$/compact/{ds}", &["POST"]),
    ("/$/backup/{ds}", &["POST"]),
    ("/$/backups/{ds}", &["POST"]),
    ("/$/reason/{ds}", &["GET", "POST", "DELETE"]),
    ("/$/reason/{ds}/auto", &["PUT", "DELETE"]),
    ("/$/reason/{ds}/query", &["GET", "PUT", "DELETE"]),
    ("/$/reason/{ds}/diagnostics", &["GET"]),
    ("/$/reason/{ds}/explain", &["POST"]),
    ("/$/reason/{ds}/diff", &["GET"]),
    ("/$/reason/{ds}/justify", &["POST"]),
    ("/$/running", &["GET"]),
    ("/$/running/{id}", &["GET", "DELETE"]),
    ("/$/tasks", &["GET"]),
    // DELETE (cancel) checks admin on the task's dataset in the handler
    ("/$/tasks/{id}", &["GET", "DELETE"]),
    ("/$/prefixes/{ds}", &["GET"]),
    ("/$/cache/clear/{ds}", &["POST"]),
    ("/$/text/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/text/{ds}/rebuild", &["POST"]),
    ("/$/geo/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/geo/{ds}/rebuild", &["POST"]),
    ("/$/geo/convert", &["POST"]),
    // evidence-profile settings (C25 §7)
    ("/$/evidence/{ds}/settings", &["GET"]),
    ("/$/evidence/{ds}/detach", &["POST"]),
    ("/$/evidence/{ds}/identities/rebuild", &["POST"]),
    ("/$/evidence/{ds}/reauthenticate", &["POST"]),
    ("/$/evidence/{ds}/projections/reconcile", &["POST"]),
    ("/$/evidence/{ds}/holds", &["GET", "POST"]),
    ("/$/evidence/{ds}/holds/{id}", &["DELETE"]),
    // durable jobs (C26 §6)
    ("/$/jobs/{ds}/settings", &["GET", "PUT"]),
    ("/$/jobs/{ds}", &["GET", "POST"]),
    ("/$/jobs/{ds}/claim", &["POST"]),
    ("/$/jobs/{ds}/recover", &["POST"]),
    ("/$/jobs/{ds}/deliveries", &["GET"]),
    ("/$/jobs/{ds}/deliveries/{id}", &["POST"]),
    ("/$/jobs/{ds}/recurring", &["GET"]),
    ("/$/jobs/{ds}/recurring/{name}", &["PUT", "POST", "DELETE"]),
    ("/$/jobs/{ds}/{id}", &["GET"]),
    ("/$/jobs/{ds}/{id}/renew", &["POST"]),
    ("/$/jobs/{ds}/{id}/publish", &["POST"]),
    ("/$/jobs/{ds}/{id}/fail", &["POST"]),
    ("/$/jobs/{ds}/{id}/cancel", &["POST"]),
    ("/$/jobs/{ds}/{id}/retry", &["POST"]),
    // git ref sync and inbound webhooks (F25 Phase 3)
    ("/$/git-sync/{ds}/config", &["GET", "PUT"]),
    ("/$/git-sync/{ds}/remotes/{remote}/sync", &["POST"]),
    ("/$/git-sync/{ds}/remotes/{remote}/runs/{id}", &["GET"]),
    ("/$/git-sync/{ds}/webhook/{remote}", &["POST"]),
    ("/$/queries/{ds}", &["GET"]),
    // suggested examples (C18 §4.6): readers suggest, admins list and remove
    ("/$/queries/{ds}/suggestions", &["GET", "POST", "DELETE"]),
    // memory settings (C18 §8.8)
    ("/$/memory/{ds}", &["GET"]),
    // the review inbox, branch review and reviewer actions (C18 §7.10, §8.9): the
    // actions write through the tools, which check the graphs and branches they touch
    ("/$/memory/{ds}/inbox", &["GET"]),
    ("/$/memory/{ds}/review/{name}", &["GET"]),
    ("/$/memory/{ds}/promote", &["POST"]),
    ("/$/memory/{ds}/reject", &["POST"]),
    ("/$/memory/{ds}/relink", &["POST"]),
    ("/$/memory/{ds}/edit", &["POST"]),
    // consolidation and retention of agent memory (C18 §8.3, §8.4)
    ("/$/memory/{ds}/consolidate", &["POST"]),
    ("/$/memory/{ds}/retention", &["POST"]),
    ("/$/memory/{ds}/maintenance", &["GET"]),
    // ingest profiles (C18 §7.4)
    ("/$/ingest/{ds}/profiles", &["GET"]),
    ("/$/ingest/{ds}/profiles/{name}", &["GET", "PUT", "DELETE"]),
    // ingestion tasks (C18 §10)
    ("/$/ingest/{ds}", &["GET", "POST"]),
    ("/$/ingest/{ds}/{task}", &["GET", "DELETE"]),
    ("/$/ingest/{ds}/{task}/confirm", &["POST"]),
    ("/$/ingest/{ds}/{task}/approve", &["POST"]),
    // assistant settings and the caller's own ask history (C18 §3.5, §6.4)
    ("/$/assistant/{ds}", &["GET"]),
    // GraphRAG community reports (C22 §2.2, §2.3): the routes decide coverage of the
    // reports graph with the guard of every other read path
    ("/$/graphrag/{ds}", &["GET"]),
    ("/$/graphrag/{ds}/build", &["POST"]),
    ("/$/graphrag/{ds}/refresh", &["POST"]),
    ("/$/graphrag/{ds}/confirm", &["POST"]),
    ("/$/graphrag/{ds}/communities", &["GET"]),
    ("/$/graphrag/{ds}/community", &["GET"]),
    ("/$/graphrag/{ds}/memberships", &["POST"]),
    ("/$/graphrag/{ds}/review", &["POST"]),
    ("/$/graphrag/{ds}/migrate", &["POST"]),
    // layered dataset settings (C19 §6)
    ("/api/v1/server/settings", &["GET"]),
    ("/api/v1/datasets/{ds}/settings", &["GET"]),
    ("/api/v1/datasets/{ds}/settings/history", &["GET"]),
    (
        "/api/v1/datasets/{ds}/settings/{kind}",
        &["GET", "PUT", "PATCH", "DELETE"],
    ),
    // server-wide settings and runtime secrets (C19 §11)
    (
        "/api/v1/server/settings/{kind}",
        &["GET", "PUT", "PATCH", "DELETE"],
    ),
    ("/api/v1/server/secrets", &["GET"]),
    ("/api/v1/server/secrets/rotate", &["POST", "PUT", "DELETE"]),
    ("/api/v1/server/secrets/{name}", &["PUT", "DELETE"]),
    // outbound notifications (C21 §8)
    ("/$/notifications", &["GET"]),
    ("/$/notifications/test/{channel}", &["POST"]),
    ("/$/watches", &["GET", "POST"]),
    ("/$/watches/{id}", &["DELETE"]),
    ("/$/watches/{id}/matches", &["GET"]),
    ("/$/watches/{id}/seen", &["POST"]),
    // the resource catalog (C30)
    ("/$/resources", &["GET", "POST"]),
    ("/$/resources/{id}", &["GET", "PUT", "DELETE"]),
    ("/$/resources/{id}/versions", &["POST"]),
    ("/$/resources/{id}/versions/{version}", &["DELETE"]),
    ("/$/resources/{id}/acceptance", &["POST", "DELETE"]),
    ("/$/resources/{id}/license", &["GET"]),
    ("/$/resources/{id}/notice", &["GET"]),
    ("/$/resources/{id}/header", &["GET"]),
    ("/$/resources/{id}/recipes", &["GET"]),
    ("/$/resources/{id}/install/{ds}", &["POST"]),
    ("/$/source-grants", &["GET", "PUT"]),
    ("/$/resources/{id}/usage", &["GET"]),
    ("/$/resources/{id}/check", &["POST"]),
    ("/$/resources/{id}/schedule", &["GET", "PUT"]),
    ("/$/resources/{id}/versions/{version}/fetch", &["POST"]),
    ("/$/resources/{id}/versions/{version}/mirror", &["POST"]),
    ("/$/resources/{id}/versions/{version}/retire", &["POST"]),
    ("/$/sources", &["GET"]),
    ("/$/sources/storage", &["GET"]),
    ("/$/sources/plan", &["POST"]),
    ("/$/sources/harvest", &["POST"]),
    ("/$/sources/{ds}/load", &["POST"]),
    ("/$/sources/{ds}/manifests/{commit}", &["GET"]),
    ("/$/sources/{ds}/manifests/{commit}/reload", &["POST"]),
    ("/$/resources/{id}/versions/{version}/recipe", &["GET"]),
    (
        "/$/resources/{id}/versions/{version}/lock",
        &["GET", "POST"],
    ),
    (
        "/$/resources/{id}/versions/{version}/bundle/{ds}",
        &["POST"],
    ),
    (
        "/$/resources/{id}/versions/{version}/lock/propose/{ds}",
        &["POST"],
    ),
    ("/$/resources/{id}/mint/{ds}", &["POST"]),
    // linked-data publishing front end (C32): filtered by the handlers to datasets and
    // graphs the caller may read
    ("/ld", &["GET"]),
    ("/ld/doc", &["GET"]),
    ("/ld/search", &["GET"]),
    ("/ld/resources/{id}/doc", &["GET"]),
    ("/$/ontology/{ds}/doc", &["GET"]),
    ("/ols4/api", &["GET"]),
    ("/ols4/api/search", &["GET"]),
    ("/ols4/api/select", &["GET"]),
    ("/ols4/api/suggest", &["GET"]),
    ("/ols4/api/ontologies", &["GET"]),
    ("/ols4/api/ontologies/{id}", &["GET"]),
    ("/ols4/api/ontologies/{id}/terms", &["GET"]),
    ("/ols4/api/ontologies/{id}/terms/{iri}", &["GET"]),
    ("/ols4/api/ontologies/{id}/terms/{iri}/{relation}", &["GET"]),
    ("/ld/ns/{prefix}", &["GET"]),
    ("/ld/ns/{prefix}/", &["GET"]),
    ("/ld/ns/{prefix}/{*local}", &["GET"]),
    ("/$/asks/{ds}", &["GET", "DELETE"]),
    ("/$/asks/{ds}/{id}/feedback", &["POST"]),
    ("/$/queries/{ds}/{name}", &["GET", "PUT", "DELETE"]),
    ("/$/queries/{ds}/{name}/versions", &["GET"]),
    ("/{ds}/queries/{name}", &["GET", "POST"]),
    // stored mappings (F19 §2.2): admin stores them, write runs them
    ("/$/mappings/{ds}", &["GET"]),
    ("/$/mappings/{ds}/{name}", &["GET", "PUT", "DELETE"]),
    ("/$/mappings/{ds}/{name}/versions", &["GET"]),
    ("/{ds}/mappings/{name}/run", &["POST"]),
    // incremental views and live queries (F13): readers list views and subscribe,
    // admins define them
    ("/$/views/{ds}", &["GET"]),
    ("/$/views/{ds}/{name}", &["GET", "PUT", "DELETE"]),
    ("/$/views/{ds}/{name}/rebuild", &["POST"]),
    ("/$/view-graphs/{ds}", &["GET"]),
    ("/$/view-graphs/{ds}/declassify", &["POST"]),
    ("/{ds}/live", &["GET"]),
    ("/{ds}/live/ws", &["GET"]),
    // graph algorithms (F14): a run that writes also needs write on the dataset
    ("/$/algo/{ds}/run", &["POST"]),
    ("/$/algo/{ds}/export", &["POST"]),
    ("/$/algo/{ds}/projections", &["GET"]),
    ("/$/algo/{ds}/projections/{name}", &["GET", "PUT", "DELETE"]),
    ("/$/commits/{ds}", &["GET"]),
    ("/$/commits/{ds}/timeline", &["GET"]),
    ("/$/commits/{ds}/{reference}", &["GET"]),
    // branches and merges: the handlers check each branch a request names
    ("/$/branches/{ds}", &["GET", "POST", "PATCH"]),
    ("/$/branches/{ds}/{name}", &["GET", "PATCH", "DELETE"]),
    ("/$/branches/{ds}/{name}/relink", &["POST"]),
    ("/$/gate/{ds}/{name}", &["GET", "PUT"]),
    ("/$/gate/{ds}/{name}/runs", &["GET"]),
    // governed vocabularies and change requests (U12, item 627): the handlers check
    // the branches and the vocabulary roles
    ("/$/vocabularies/{ds}", &["GET"]),
    ("/$/vocabularies/{ds}/{id}", &["GET", "PUT", "DELETE"]),
    ("/api/v1/datasets/{ds}/merge-requests", &["GET", "POST"]),
    ("/api/v1/datasets/{ds}/change-requests", &["GET", "POST"]),
    (
        "/api/v1/datasets/{ds}/merge-requests/{id}",
        &["GET", "PATCH"],
    ),
    (
        "/api/v1/datasets/{ds}/change-requests/{id}",
        &["GET", "PATCH"],
    ),
    (
        "/api/v1/datasets/{ds}/merge-requests/{id}/reviews",
        &["POST"],
    ),
    (
        "/api/v1/datasets/{ds}/change-requests/{id}/reviews",
        &["POST"],
    ),
    ("/api/v1/datasets/{ds}/merge-requests/{id}/merge", &["POST"]),
    (
        "/api/v1/datasets/{ds}/change-requests/{id}/merge",
        &["POST"],
    ),
    ("/$/merge/{ds}", &["GET", "POST"]),
    ("/$/revert/{ds}", &["GET", "POST"]),
    ("/$/cherry-pick/{ds}", &["GET", "POST"]),
    ("/$/commit-graph/{ds}", &["GET"]),
    ("/$/vector/{ds}", &["GET"]),
    ("/$/vector/{ds}/{name}", &["GET", "PUT", "DELETE"]),
    ("/$/vector/{ds}/{name}/rebuild", &["POST"]),
    ("/$/vector/{ds}/{name}/reembed", &["POST"]),
    ("/$/vector/{ds}/{name}/recall", &["POST"]),
    ("/$/vector/{ds}/{name}/projection", &["GET", "POST"]),
    ("/$/vector-projections/{ds}", &["GET"]),
    ("/$/snapshots/{ds}", &["GET", "POST"]),
    ("/$/snapshots/{ds}/{name}", &["GET", "DELETE"]),
    ("/$/snapshots/{ds}/{name}/rebase", &["POST"]),
    ("/$/snapshots/{ds}/{name}/text", &["PUT", "DELETE"]),
    ("/$/history/{ds}", &["GET", "PUT"]),
    ("/$/validation/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/validation/{ds}/timeline", &["GET"]),
    ("/$/validation/{ds}/results", &["GET", "POST"]),
    ("/$/validation/{ds}/backfill", &["POST"]),
    ("/$/validation/{ds}/introduced", &["POST"]),
    ("/$/rdfs/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/service-cache/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/describe/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/aggregate-errors/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/quota/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/compaction/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/tiering/{ds}", &["GET"]),
    // the formatter and the linter (feature `fmt`); `serve --format-endpoint` is checked
    // by the handlers
    ("/$/format", &["POST"]),
    ("/$/lint", &["POST"]),
    // MCP (`serve --mcp`): every message is checked against the caller's datasets
    ("/mcp", &["*"]),
    // model providers (spec C18 §3.4): `serve --model-config` and the `models` settings
    ("/$/models", &["GET"]),
    ("/$/models/{name}/test", &["POST"]),
    ("/$/models/usage", &["GET"]),
    // backup repositories (feature `backup`)
    ("/$/repositories", &["GET", "POST"]),
    ("/$/repositories/{repo}", &["GET", "PUT", "DELETE"]),
    ("/$/repositories/{repo}/protected/{backup}", &["GET"]),
    ("/$/repositories/{repo}/protected/{backup}/check", &["POST"]),
    (
        "/$/repositories/{repo}/protected/{backup}/restore",
        &["POST"],
    ),
    ("/$/repositories/{repo}/test", &["POST"]),
    ("/$/repositories/{repo}/verify", &["POST"]),
    ("/$/repositories/{repo}/backups", &["GET", "POST"]),
    ("/$/repositories/{repo}/copy", &["POST"]),
    ("/$/server/backups", &["POST"]),
    ("/$/repositories/{repo}/gc", &["POST"]),
    ("/$/repositories/{repo}/locks", &["GET"]),
    ("/$/repositories/{repo}/locks/{id}", &["DELETE"]),
    ("/api/v1/datasets/{ds}/backups", &["GET", "POST"]),
    (
        "/api/v1/datasets/{ds}/backups/{repo}/{backup}",
        &["GET", "DELETE"],
    ),
    (
        "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore",
        &["POST"],
    ),
    (
        "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify",
        &["POST"],
    ),
    ("/$/backup-policies", &["GET", "POST"]),
    ("/$/backup-policies/preview", &["POST"]),
    ("/$/backup-policies/{policy}", &["GET", "PUT", "DELETE"]),
    ("/$/backup-policies/{policy}/run", &["POST"]),
    ("/$/backup-policies/{policy}/retention", &["POST"]),
    ("/$/backup-policies/{policy}/runs", &["GET"]),
    ("/$/auth/config", &["GET"]),
    ("/$/auth/login", &["POST"]),
    ("/$/auth/logout", &["POST"]),
    ("/$/auth/oidc/login", &["GET"]),
    ("/$/auth/oidc/callback", &["GET"]),
    ("/$/auth/oidc/backchannel-logout", &["POST"]),
    ("/$/auth/oidc/frontchannel-logout", &["GET"]),
    ("/$/auth/tokens", &["GET", "POST", "DELETE"]),
    ("/$/auth/tokens/{id}", &["DELETE"]),
    ("/$/auth/device", &["POST"]),
    ("/$/auth/device/{user_code}", &["GET"]),
    ("/$/auth/device/{user_code}/approve", &["POST"]),
    ("/$/auth/device/{user_code}/deny", &["POST"]),
    ("/$/auth/cli/authorize", &["POST"]),
    ("/$/auth/token", &["POST"]),
    ("/{ds}", &["*"]),
    ("/{ds}/sparql", &["*"]),
    ("/{ds}/query", &["*"]),
    ("/{ds}/update", &["POST"]),
    ("/{ds}/data", &["*"]),
    ("/{ds}/get", &["GET", "HEAD"]),
    ("/{ds}/upload", &["POST"]),
    // RDF Patch: POST and PATCH apply, OPTIONS lists them, the others are 405
    ("/{ds}/patch", &["*"]),
    ("/{ds}/explain", &["GET", "POST"]),
    // the memory tools over HTTP (feature `mcp`, spec C18 §10)
    ("/{ds}/check", &["POST"]),
    ("/{ds}/recall", &["POST"]),
    ("/{ds}/memory/link", &["POST"]),
    ("/{ds}/memory/template", &["POST"]),
    ("/{ds}/memory/timeline", &["POST"]),
    ("/{ds}/memory/episode", &["POST"]),
    ("/{ds}/sparql/diff", &["POST"]),
    ("/{ds}/sparql/diagnose", &["POST"]),
    // the explanation of a query (feature `mcp`, spec C18 §6.6)
    ("/{ds}/sparql/explain", &["POST"]),
    // the asking pipeline (feature `mcp`, spec C18 §5)
    ("/{ds}/ask", &["POST"]),
    // `assert_facts` and the memory brief over HTTP (C18 Phase 3m-a)
    ("/{ds}/facts", &["POST"]),
    ("/{ds}/memory/brief", &["POST"]),
    // retained-reference resolution of the evidence profile (C25 §3 and §8)
    ("/{ds}/claims/resolve", &["POST"]),
    ("/{ds}/temporal/select", &["POST"]),
    // authenticated claim proposals of the evidence profile (C25 §5 and §7)
    ("/{ds}/claims", &["POST"]),
    // review decisions, accepted projections and withdrawals (C25 §5 and §6)
    ("/{ds}/claims/review", &["POST"]),
    ("/{ds}/claims/withdraw", &["POST"]),
    // resolution maps of identity reviews (C25 §6)
    ("/{ds}/claims/identities", &["POST"]),
    ("/{ds}/claims/dependents", &["POST"]),
    // `register_source` and `list_sources` over HTTP (C18 Phase 3m-b)
    ("/{ds}/sources", &["GET", "POST"]),
    ("/{ds}/text", &["GET", "POST"]),
    ("/{ds}/diff", &["GET"]),
    ("/{ds}/changes", &["GET"]),
    ("/{ds}/history", &["GET"]),
    ("/{ds}/shacl", &["POST"]),
    ("/{ds}/shex", &["POST"]),
    ("/{ds}/geo", &["GET"]),
    ("/{ds}/prefixes", &["*"]),
    // the GraphQL endpoint (feature `graphql`)
    ("/{ds}/graphql", &["GET", "POST"]),
    ("/{ds}/graphql/schema", &["GET"]),
    ("/$/graphql/{ds}", &["GET", "PUT", "DELETE"]),
    ("/$/graphql/{ds}/versions", &["GET"]),
    ("/$/graphql/{ds}/draft", &["GET"]),
    // openCypher queries and their settings (feature `cypher`)
    ("/{ds}/cypher", &["GET", "POST"]),
    ("/$/cypher/{ds}", &["GET", "PUT"]),
    // Graph Store direct naming (`serve --gsp-direct-naming`)
    ("/{ds}/{*graph}", &["*"]),
];

/// Routes of the CLI grants: they identify the client by a device code or a PKCE
/// verifier, never by cookies, so they need no CSRF token.
fn cli_grant_route(route: &str) -> bool {
    matches!(route, "/$/auth/device" | "/$/auth/token")
}

fn safe(m: &Method) -> bool {
    matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Whether a request on a safe method writes: an ontology read with
/// `imports=fetch` fetches the missing imports and commits each into its graph (spec F21,
/// roadmap item 559), so it needs admin access and passes both CSRF gates as a write
/// does (spec C09 §5.3). Any `imports=fetch` among repeated parameters counts.
pub fn writes_on_read(route: &str, uri: &Uri) -> bool {
    matches!(
        route,
        "/$/ontology/{ds}"
            | "/$/ontology/{ds}/axioms"
            | "/$/ontology/{ds}/entities"
            | "/$/ontology/{ds}/entity"
            | "/$/ontology/{ds}/classification"
            | "/$/ontology/{ds}/hierarchy"
            | "/$/ontology/{ds}/individuals"
            | "/$/ontology/{ds}/term"
            | "/$/ontology/{ds}/search"
    ) && uri.query().is_some_and(|q| {
        form_urlencoded::parse(q.as_bytes()).any(|(k, v)| k == "imports" && v == "fetch")
    })
}

fn has_param(uri: &Uri, k: &str) -> bool {
    uri.query()
        .is_some_and(|q| form_urlencoded::parse(q.as_bytes()).any(|(a, _)| a == k))
}

fn media_type(h: &HeaderMap) -> String {
    h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// The permission a request to `route` needs; `None` for a template not in the table.
pub fn need(route: &str, method: &Method, uri: &Uri, headers: &HeaderMap) -> Option<Need> {
    use Level::*;
    use Need::*;
    let get = matches!(*method, Method::GET | Method::HEAD);
    Some(match route {
        "/"
        | "/ui"
        | "/ui/"
        | "/ui/{*path}"
        | "/$/ping"
        | "/$/ready"
        | "/$/health/primary"
        | "/$/health/replica"
        | "/$/health/read"
        | "/$/whoami" => Public,
        // describes the binary's API, not its data or configuration
        "/api/v1/openapi.json" | "/api/v1/openapi.yaml" => Public,
        // the built-in SKOS shapes: text compiled into the binary, not data
        "/$/skos/shapes" => Caller,
        // where MCP clients find the authorization server, before they hold a token
        "/.well-known/oauth-protected-resource" | "/.well-known/oauth-protected-resource/mcp" => {
            Public
        }
        // inbound git sync webhooks authenticate via HMAC-SHA256 signature headers
        "/$/git-sync/{ds}/webhook/{remote}" => Public,
        "/$/auth/config"
        | "/$/auth/login"
        | "/$/auth/oidc/login"
        | "/$/auth/oidc/callback"
        | "/$/auth/oidc/backchannel-logout"
        | "/$/auth/oidc/frontchannel-logout"
        | "/$/auth/device"
        | "/$/auth/token" => Public,
        "/$/auth/logout" => Caller,
        "/$/auth/tokens" if *method == Method::DELETE => Server(ServerPerm::ServerAdmin),
        "/$/auth/tokens" | "/$/auth/tokens/{id}" => Authed,
        "/$/auth/device/{user_code}"
        | "/$/auth/device/{user_code}/approve"
        | "/$/auth/device/{user_code}/deny"
        | "/$/auth/cli/authorize" => Interactive,
        "/$/server" | "/$/status" | "/$/running" | "/$/running/{id}" | "/$/tasks" | "/$/tasks/{id}" => Caller,
        // filtered by the handlers: datasets the caller may read (stats), administers
        // (backup files); the validators read no dataset
        "/$/stats"
        | "/$/backups-list"
        | "/$/validate/query"
        | "/$/validate/update"
        | "/$/validate/iri"
        | "/$/validate/data"
        | "/$/validate/langtag" => Caller,
        // reads no dataset; `--format-endpoint authenticated|off` is the handler's
        "/$/format" | "/$/lint" => Caller,
        // each tool call reads or writes the datasets its caller may (`mcp::http`)
        "/mcp" => Caller,
        // a pure computation over the request's literals
        "/$/geo/convert" => Caller,
        "/$/metrics" | "/$/server/memory" => Server(ServerPerm::Metrics),
        // Exact POST run admission selects Query/Read or Update/Write from its body
        // before the restore guard. Other methods retain their previous policy.
        "/$/algo/{ds}/run" if *method == Method::POST => Caller,
        // Projections are definitions that an admin sets.
        "/$/algo/{ds}/run" | "/$/algo/{ds}/export" | "/$/algo/{ds}/projections" => Dataset(Read),
        "/$/algo/{ds}/projections/{name}" if get => Dataset(Read),
        "/$/algo/{ds}/projections/{name}" => Dataset(Admin),
        "/$/views/{ds}" | "/{ds}/live" | "/{ds}/live/ws" => Dataset(Read),
        "/$/views/{ds}/{name}" if get => Dataset(Read),
        "/$/views/{ds}/{name}" | "/$/views/{ds}/{name}/rebuild" => Dataset(Admin),
        // the marks cover every branch, which the handlers check
        "/$/view-graphs/{ds}" | "/$/view-graphs/{ds}/declassify" => Dataset(Admin),
        "/$/queries/{ds}/suggestions" if *method == Method::POST => Dataset(Read),
        "/$/queries/{ds}/suggestions" => Dataset(Admin),
        "/$/memory/{ds}" => Dataset(Read),
        "/$/memory/{ds}/inbox"
        | "/$/memory/{ds}/review/{name}"
        | "/$/memory/{ds}/promote"
        | "/$/memory/{ds}/reject"
        | "/$/memory/{ds}/relink"
        | "/$/memory/{ds}/edit" => Dataset(Read),
        // a consolidation writes through the tools as its caller; `auto` needs admin
        "/$/memory/{ds}/consolidate" | "/$/memory/{ds}/maintenance" => Dataset(Read),
        // retention deletes graphs
        "/$/memory/{ds}/retention" => Dataset(Admin),
        "/$/ingest/{ds}/profiles" | "/$/ingest/{ds}/profiles/{name}" if get => Dataset(Read),
        "/$/ingest/{ds}/profiles/{name}" => Dataset(Admin),
        // a task writes through the tools as its caller, which check the grants on the
        // graphs and branches; a task is visible to its owner and the dataset's admins
        "/$/ingest/{ds}"
        | "/$/ingest/{ds}/{task}"
        | "/$/ingest/{ds}/{task}/confirm"
        | "/$/ingest/{ds}/{task}/approve" => Dataset(Read),
        "/$/assistant/{ds}" => Dataset(Read),
        _ if get && writes_on_read(route, uri) => Dataset(Admin),
        // the axioms of the ontology are read with read access and edited with write
        "/$/ontology/{ds}/axioms" if get => Dataset(Read),
        "/$/ontology/{ds}/axioms" => Dataset(Write),
        // an entity is read with read access and removed with write
        "/$/ontology/{ds}/entity" if get => Dataset(Read),
        "/$/ontology/{ds}/entity" => Dataset(Write),
        // the import map is read with read access and changed with admin, since a
        // catalog upload or a fetch also changes the dataset's map (spec U12)
        "/$/ontology/{ds}/imports" if get => Dataset(Read),
        "/$/ontology/{ds}/imports"
        | "/$/ontology/{ds}/imports/catalog"
        | "/$/ontology/{ds}/imports/fetch" => Dataset(Admin),
        // automatic classification submits runs that read the whole dataset
        "/$/ontology/{ds}/auto" if get => Dataset(Read),
        "/$/ontology/{ds}/auto" => Dataset(Admin),
        "/$/ontology/{ds}/patterns/apply" => Dataset(Write),
        "/$/graphrag/{ds}"
        | "/$/graphrag/{ds}/communities"
        | "/$/graphrag/{ds}/community"
        | "/$/graphrag/{ds}/memberships" => Dataset(Read),
        // a build sends the dataset to a provider and spends the dataset's budget
        "/$/graphrag/{ds}/build"
        | "/$/graphrag/{ds}/refresh"
        | "/$/graphrag/{ds}/confirm"
        | "/$/graphrag/{ds}/migrate" => {
            Dataset(Admin)
        }
        "/$/graphrag/{ds}/review" => Dataset(Write),
        // the settings file and the model configuration are the operator's
        "/api/v1/server/settings" => Server(ServerPerm::ServerAdmin),
        "/api/v1/datasets/{ds}/settings" => Dataset(Read),
        // who changed what, evidence settings included
        "/api/v1/datasets/{ds}/settings/history" => Dataset(Admin),
        "/api/v1/datasets/{ds}/settings/{kind}"
            if get
                && !uri.path().rsplit('/').next().is_some_and(|kind| {
                    percent_encoding::percent_decode_str(kind).decode_utf8_lossy()
                        == crate::settings::evidence::NAME
                }) => Dataset(Read),
        "/api/v1/datasets/{ds}/settings/{kind}" => Dataset(Admin),
        // the model configuration and its keys: the server's outbound connections
        "/api/v1/server/settings/{kind}" | "/api/v1/server/secrets" | "/api/v1/server/secrets/rotate" | "/api/v1/server/secrets/{name}" => {
            Server(ServerPerm::ServerAdmin)
        }
        // the operator's notification channels and their deliveries (C21 §8)
        "/$/notifications" | "/$/notifications/test/{channel}" => Server(ServerPerm::ServerAdmin),
        // the caller's own watches, filtered by the handlers to the graphs it reads
        "/$/watches" | "/$/watches/{id}" | "/$/watches/{id}/matches" | "/$/watches/{id}/seen" => {
            Authed
        }
        // the server's resource catalog (C30): the handlers ask `resources::grants` for
        // the caller's tier, and a hidden id answers as one that does not exist.
        // Installing a vocabulary's prefixes also changes one dataset's settings, and a
        // load or a lock proposal writes one dataset.
        "/$/resources/{id}/install/{ds}" => Dataset(Admin),
        "/$/sources/{ds}/manifests/{commit}" => Dataset(Read),
        "/$/sources/{ds}/load"
        | "/$/sources/{ds}/manifests/{commit}/reload"
        | "/$/resources/{id}/versions/{version}/bundle/{ds}"
        | "/$/resources/{id}/versions/{version}/lock/propose/{ds}"
        | "/$/resources/{id}/mint/{ds}" => Dataset(Write),
        "/$/resources"
        | "/$/resources/{id}"
        | "/$/resources/{id}/versions"
        | "/$/resources/{id}/versions/{version}"
        | "/$/resources/{id}/acceptance"
        | "/$/resources/{id}/license"
        | "/$/resources/{id}/notice"
        | "/$/resources/{id}/header"
        | "/$/resources/{id}/usage"
        | "/$/resources/{id}/check"
        | "/$/resources/{id}/schedule"
        | "/$/resources/{id}/versions/{version}/fetch"
        | "/$/resources/{id}/versions/{version}/mirror"
        | "/$/resources/{id}/versions/{version}/retire"
        | "/$/resources/{id}/recipes"
        | "/$/resources/{id}/versions/{version}/recipe"
        | "/$/resources/{id}/versions/{version}/lock"
        | "/$/sources"
        | "/$/sources/plan"
        | "/$/sources/harvest" => Caller,
        // who sees and changes the catalog, and figures that count hidden resources
        "/$/source-grants" | "/$/sources/storage" => Server(ServerPerm::ServerAdmin),
        // linked-data publishing front end (C32): handlers enforce dataset, graph and
        // triple read permissions
        "/ld"
        | "/ld/doc"
        | "/ld/search"
        | "/ld/resources/{id}/doc"
        | "/$/ontology/{ds}/doc"
        | "/ols4/api"
        | "/ols4/api/search"
        | "/ols4/api/select"
        | "/ols4/api/suggest"
        | "/ols4/api/ontologies"
        | "/ols4/api/ontologies/{id}"
        | "/ols4/api/ontologies/{id}/terms"
        | "/ols4/api/ontologies/{id}/terms/{iri}"
        | "/ols4/api/ontologies/{id}/terms/{iri}/{relation}"
        | "/ld/ns/{prefix}"
        | "/ld/ns/{prefix}/"
        | "/ld/ns/{prefix}/{*local}" => Caller,
        // only the caller's own entries, whatever its role (C18 §6.4)
        "/$/asks/{ds}" | "/$/asks/{ds}/{id}/feedback" => Dataset(Read),
        // endpoints, models, budgets and the secret names of the operator's providers
        "/$/models" | "/$/models/{name}/test" | "/$/models/usage" => {
            Server(ServerPerm::ServerAdmin)
        }
        "/$/datasets" if get => Caller,
        "/$/datasets" => Server(ServerPerm::ServerAdmin),
        "/$/datasets/{ds}/rename" => Server(ServerPerm::ServerAdmin),
        "/$/datasets/{ds}" if get => Dataset(Read),
        "/$/datasets/{ds}" => Dataset(Admin),
        // visible on some branch: the handlers check the branches a request names
        "/$/branches/{ds}"
        | "/$/branches/{ds}/{name}"
        | "/$/branches/{ds}/{name}/relink"
        | "/$/gate/{ds}/{name}"
        | "/$/gate/{ds}/{name}/runs"
        | "/$/vocabularies/{ds}"
        | "/$/vocabularies/{ds}/{id}"
        | "/api/v1/datasets/{ds}/merge-requests"
        | "/api/v1/datasets/{ds}/change-requests"
        | "/api/v1/datasets/{ds}/merge-requests/{id}"
        | "/api/v1/datasets/{ds}/change-requests/{id}"
        | "/api/v1/datasets/{ds}/merge-requests/{id}/reviews"
        | "/api/v1/datasets/{ds}/change-requests/{id}/reviews"
        | "/api/v1/datasets/{ds}/merge-requests/{id}/merge"
        | "/api/v1/datasets/{ds}/change-requests/{id}/merge"
        | "/$/merge/{ds}"
        | "/$/revert/{ds}"
        | "/$/cherry-pick/{ds}"
        | "/$/commit-graph/{ds}"
        // a form's check or save names its branch in the body: the handlers check write
        // on the branch it resolves to
        | "/$/forms/{ds}/check"
        | "/$/forms/{ds}/save" => Dataset(Read),
        "/$/ready/{ds}"
        | "/$/stats/{ds}"
        | "/$/schema/{ds}"
        | "/$/schema/{ds}/classes"
        | "/$/schema/{ds}/predicates"
        | "/$/schema/{ds}/shapes"
        | "/$/schema/{ds}/constraints"
        | "/$/schema/{ds}/profiles"
        | "/$/schema/{ds}/diff"
        | "/$/ontology/{ds}"
        | "/$/ontology/{ds}/entities"
        | "/$/ontology/{ds}/check"
        // a run that writes its taxonomy checks write in the handler
        | "/$/ontology/{ds}/classify"
        | "/$/ontology/{ds}/guards"
        | "/$/ontology/{ds}/module"
        | "/$/ontology/{ds}/parse"
        | "/$/ontology/{ds}/dl-query"
        | "/$/ontology/{ds}/diff"
        | "/$/ontology/{ds}/iri-policy"
        | "/$/ontology/{ds}/search"
        | "/$/ontology/{ds}/hierarchy"
        | "/$/ontology/{ds}/individuals"
        | "/$/ontology/{ds}/classification"
        | "/$/ontology/{ds}/term"
        | "/$/ontology/{ds}/patterns/preview"
        // co-editing presence checks write in the handler when mode is editing
        | "/$/ontology/{ds}/coedit/presence"
        | "/$/ontology/{ds}/coedit/stream"
        | "/$/graph/{ds}/groups"
        | "/$/graph/{ds}/facets"
        | "/$/forms/{ds}"
        | "/$/reason/{ds}/diagnostics"
        | "/$/reason/{ds}/explain"
        | "/$/reason/{ds}/diff"
        | "/$/reason/{ds}/justify"
        | "/$/prefixes/{ds}"
        | "/$/commits/{ds}"
        | "/$/commits/{ds}/timeline"
        | "/$/commits/{ds}/{reference}"
        | "/$/queries/{ds}"
        | "/$/queries/{ds}/{name}/versions"
        | "/$/mappings/{ds}"
        | "/$/mappings/{ds}/{name}/versions"
        | "/{ds}/queries/{name}"
        | "/$/vector/{ds}"
        | "/$/vector/{ds}/{name}/recall"
        | "/$/vector/{ds}/{name}/projection"
        | "/$/vector-projections/{ds}"
        | "/{ds}/sparql"
        | "/{ds}/query"
        | "/{ds}/explain"
        | "/{ds}/check"
        | "/{ds}/recall"
        | "/{ds}/memory/link"
        | "/{ds}/memory/template"
        | "/{ds}/memory/timeline"
        | "/{ds}/claims/resolve"
        | "/{ds}/temporal/select"
        | "/{ds}/claims/identities"
        | "/{ds}/claims/dependents"
        | "/{ds}/sparql/diagnose"
        | "/{ds}/sparql/diff"
        | "/{ds}/sparql/explain"
        | "/{ds}/ask"
        | "/{ds}/text"
        | "/{ds}/diff"
        | "/{ds}/changes"
        | "/{ds}/history"
        | "/{ds}/get"
        | "/{ds}/shacl"
        | "/{ds}/shex"
        | "/$/validation/{ds}/timeline"
        | "/$/validation/{ds}/results"
        | "/$/validation/{ds}/introduced"
        | "/{ds}/geo"
        | "/{ds}/cypher"
        | "/{ds}/graphql"
        | "/{ds}/graphql/schema"
        | "/$/graphql/{ds}/versions"
        | "/$/graphql/{ds}/draft" => Dataset(Read),
        // any reader keeps private stored queries of its own: the catalog requires admin
        // for dataset-visible definitions, updates and other owners' queries
        "/$/queries/{ds}/{name}" => Dataset(Read),
        "/$/reason/{ds}"
        | "/$/reason/{ds}/query"
        | "/$/text/{ds}"
        | "/$/geo/{ds}"
        | "/$/vector/{ds}/{name}"
        | "/$/mappings/{ds}/{name}"
        | "/$/snapshots/{ds}"
        | "/$/snapshots/{ds}/{name}"
        | "/$/history/{ds}"
        | "/$/validation/{ds}"
        | "/$/rdfs/{ds}"
        | "/$/describe/{ds}"
        | "/$/aggregate-errors/{ds}"
        | "/$/quota/{ds}"
        | "/$/compaction/{ds}"
        | "/$/tiering/{ds}"
        | "/$/graphql/{ds}"
        | "/$/cypher/{ds}"
        | "/{ds}/prefixes"
            if get =>
        {
            Dataset(Read)
        }
        // prefixes are dataset content; snapshots and history retention pin storage
        "/{ds}/prefixes" => Dataset(Write),
        // a storage quota is the operator's limit on a dataset, not its admins'
        "/$/quota/{ds}" => Server(ServerPerm::ServerAdmin),
        "/$/reason/{ds}"
        | "/$/reason/{ds}/auto"
        | "/$/reason/{ds}/query"
        | "/$/text/{ds}"
        | "/$/text/{ds}/rebuild"
        | "/$/geo/{ds}"
        | "/$/geo/{ds}/rebuild"
        // the definitions name the graphs workers publish into
        | "/$/jobs/{ds}/settings"
        | "/$/git-sync/{ds}/config"
        // resuming restored work decides which uncertain effects may happen again
        | "/$/jobs/{ds}/recover"
        | "/$/jobs/{ds}/deliveries"
        | "/$/jobs/{ds}/deliveries/{id}"
        | "/$/jobs/{ds}/recurring"
        | "/$/jobs/{ds}/recurring/{name}"
        // the settings name the protected graphs and review policies
        | "/$/evidence/{ds}/settings"
        | "/$/evidence/{ds}/detach"
        | "/$/evidence/{ds}/identities/rebuild"
        | "/$/evidence/{ds}/reauthenticate"
        | "/$/evidence/{ds}/projections/reconcile"
        // holds name commits of any branch and decide retained history
        | "/$/evidence/{ds}/holds"
        | "/$/evidence/{ds}/holds/{id}"
        | "/$/vector/{ds}/{name}"
        | "/$/vector/{ds}/{name}/rebuild"
        | "/$/vector/{ds}/{name}/reembed"
        | "/$/datasets/{ds}/clone"
        | "/$/export/{ds}"
        | "/$/compact/{ds}"
        | "/$/compaction/{ds}"
        | "/$/backup/{ds}"
        | "/$/backups/{ds}"
        | "/$/cache/clear/{ds}"
        | "/$/snapshots/{ds}"
        | "/$/snapshots/{ds}/{name}"
        | "/$/snapshots/{ds}/{name}/rebase"
        | "/$/snapshots/{ds}/{name}/text"
        | "/$/history/{ds}"
        // a stored mapping names connections, and can read any table they reach
        | "/$/mappings/{ds}/{name}"
        | "/$/validation/{ds}"
        | "/$/validation/{ds}/backfill"
        | "/$/graphql/{ds}"
        | "/$/cypher/{ds}"
        | "/$/rdfs/{ds}"
        | "/$/describe/{ds}"
        | "/$/service-cache/{ds}"
        | "/$/aggregate-errors/{ds}" => Dataset(Admin),
        // backups: the listing is filtered by the handler (names and types for dataset
        // admins); a backup's handlers also check that it belongs to `{ds}`, and a
        // restore needs admin on its target
        "/$/repositories" if get => Caller,
        "/$/repositories"
        | "/$/repositories/{repo}"
        | "/$/repositories/{repo}/protected/{backup}"
        | "/$/repositories/{repo}/protected/{backup}/check"
        | "/$/repositories/{repo}/protected/{backup}/restore"
        | "/$/repositories/{repo}/test"
        | "/$/repositories/{repo}/verify"
        | "/$/repositories/{repo}/backups"
        | "/$/repositories/{repo}/copy"
        | "/$/server/backups"
        | "/$/repositories/{repo}/gc"
        | "/$/repositories/{repo}/locks"
        | "/$/repositories/{repo}/locks/{id}"
        | "/$/backup-policies"
        | "/$/backup-policies/preview"
        | "/$/backup-policies/{policy}"
        | "/$/backup-policies/{policy}/run"
        | "/$/backup-policies/{policy}/retention"
        | "/$/backup-policies/{policy}/runs" => Server(ServerPerm::ServerAdmin),
        "/api/v1/datasets/{ds}/backups" | "/api/v1/datasets/{ds}/backups/{repo}/{backup}" if get => Dataset(Read),
        "/api/v1/datasets/{ds}/backups"
        | "/api/v1/datasets/{ds}/backups/{repo}/{backup}"
        | "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore"
        | "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify" => Dataset(Admin),
        "/api/v1/datasets/{ds}/replication"
        | "/api/v1/datasets/{ds}/replication/commits"
        | "/api/v1/datasets/{ds}/replication/captures"
        | "/api/v1/datasets/{ds}/replication/captures/{id}"
        | "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}"
        | "/api/v1/datasets/{ds}/settings/replication" => Dataset(Read),
        "/api/v1/datasets/{ds}/replication/promote"
        | "/api/v1/datasets/{ds}/replication/demote"
        | "/api/v1/datasets/{ds}/replication/follow"
        | "/api/v1/datasets/{ds}/replication/pause"
        | "/api/v1/datasets/{ds}/replication/resume"
        | "/api/v1/datasets/{ds}/replication/reseed" => Server(ServerPerm::ServerAdmin),
        "/{ds}/update"
        | "/{ds}/upload"
        | "/{ds}/facts"
        | "/{ds}/memory/episode"
        | "/{ds}/claims"
        | "/{ds}/claims/review"
        | "/{ds}/claims/withdraw"
        | "/{ds}/mappings/{name}/run" => Dataset(Write),
        "/{ds}/memory/brief" => Dataset(Read),
        // inspection of visible runs reads, and every transition writes
        "/$/jobs/{ds}" | "/$/jobs/{ds}/{id}" if get => Dataset(Read),
        // the handler shows a run only to its requester and to admins of the dataset
        "/$/git-sync/{ds}/remotes/{remote}/runs/{id}" => Dataset(Read),
        "/$/jobs/{ds}"
        | "/$/jobs/{ds}/claim"
        | "/$/jobs/{ds}/{id}/renew"
        | "/$/jobs/{ds}/{id}/publish"
        | "/$/jobs/{ds}/{id}/fail"
        | "/$/jobs/{ds}/{id}/cancel"
        | "/$/jobs/{ds}/{id}/retry"
        | "/$/git-sync/{ds}/remotes/{remote}/sync" => Dataset(Write),
        "/{ds}/sources" if get => Dataset(Read),
        "/{ds}/sources" => Dataset(Write),
        // a method that is refused anyway needs only read, so a reader learns the 405
        "/{ds}/patch" if safe(method) => Dataset(Read),
        "/{ds}/patch" => Dataset(Write),
        "/{ds}/data" | "/{ds}/{*graph}" if get => Dataset(Read),
        "/{ds}/data" | "/{ds}/{*graph}" => Dataset(Write),
        "/{ds}" => {
            let ct = media_type(headers);
            if has_param(uri, "update") || ct == "application/sparql-update" {
                Dataset(Write)
            } else if has_param(uri, "query")
                || ct == "application/sparql-query"
                || safe(method)
                // the body may hold `update=` or nothing usable: `dataset_root` re-checks
                // write for anything but a query
                || (*method == Method::POST && ct == "application/x-www-form-urlencoded")
            {
                Dataset(Read)
            } else {
                Dataset(Write)
            }
        }
        _ => return None,
    })
}

/// The endpoint of a request that needs a level on a dataset, for grants limited to some
/// endpoints; `None` for routes that need `admin`, which only unlimited grants give.
pub fn endpoint(route: &str, method: &Method, uri: &Uri, headers: &HeaderMap) -> Option<Endpoint> {
    let get = matches!(*method, Method::GET | Method::HEAD);
    Some(match route {
        // a run of a stored query or update: the handler checks the query endpoint for
        // a SPARQL query, the graphql endpoint for a GraphQL one, and write through the
        // update endpoint for an update, once it knows which the definition is
        "/{ds}/queries/{name}" => return None,
        // keeping a private query needs the query endpoint, as C16 says
        "/$/queries/{ds}/{name}" if !get => Endpoint::Query,
        "/{ds}/sparql"
        | "/{ds}/query"
        | "/{ds}/explain"
        | "/{ds}/check"
        | "/{ds}/recall"
        | "/{ds}/memory/link"
        | "/{ds}/memory/template"
        | "/{ds}/memory/timeline"
        | "/{ds}/claims/resolve"
        | "/{ds}/temporal/select"
        | "/{ds}/claims/identities"
        | "/{ds}/claims/dependents"
        | "/{ds}/sparql/diagnose"
        | "/{ds}/sparql/diff"
        | "/{ds}/sparql/explain"
        | "/{ds}/ask"
        | "/{ds}/memory/brief"
        | "/{ds}/text"
        | "/{ds}/geo"
        | "/{ds}/live" | "/{ds}/live/ws"
        | "/$/algo/{ds}/export"
        | "/$/graph/{ds}/groups"
        | "/$/graph/{ds}/facets"
        | "/$/graphrag/{ds}/memberships"
        | "/$/reason/{ds}/explain"
        | "/$/reason/{ds}/diff"
        | "/$/reason/{ds}/justify"
        | "/$/forms/{ds}" => Endpoint::Query,
        "/$/forms/{ds}/check" | "/$/forms/{ds}/save" => Endpoint::Update,
        "/$/ontology/{ds}/entity" if !get => Endpoint::Update,
        "/$/ontology/{ds}"
        | "/$/ontology/{ds}/check"
        | "/$/ontology/{ds}/classify"
        | "/$/ontology/{ds}/guards"
        | "/$/ontology/{ds}/module"
        | "/$/ontology/{ds}/parse"
        | "/$/ontology/{ds}/dl-query"
        | "/$/ontology/{ds}/entities"
        | "/$/ontology/{ds}/iri-policy"
        | "/$/ontology/{ds}/search"
        | "/$/ontology/{ds}/hierarchy"
        | "/$/ontology/{ds}/individuals"
        | "/$/ontology/{ds}/classification"
        | "/$/ontology/{ds}/term"
        | "/$/ontology/{ds}/patterns/preview"
        // co-editing presence checks write in the handler when mode is editing
        | "/$/ontology/{ds}/coedit/presence"
        | "/$/ontology/{ds}/coedit/stream"
        | "/$/ontology/{ds}/entity" => Endpoint::Query,
        "/$/ontology/{ds}/axioms" if get => Endpoint::Query,
        "/$/ontology/{ds}/axioms" | "/$/ontology/{ds}/patterns/apply" => Endpoint::Update,
        "/$/ontology/{ds}/imports" if get => Endpoint::Query,
        "/$/ontology/{ds}/auto" if get => Endpoint::Query,
        "/$/ontology/{ds}/imports"
        | "/$/ontology/{ds}/imports/catalog"
        | "/$/ontology/{ds}/imports/fetch" => Endpoint::Update,
        "/{ds}/cypher" => Endpoint::Query,
        "/{ds}/graphql" | "/{ds}/graphql/schema" => Endpoint::Graphql,
        "/{ds}/update"
        | "/{ds}/facts"
        | "/{ds}/memory/episode"
        | "/{ds}/claims"
        | "/{ds}/claims/review"
        | "/{ds}/claims/withdraw" => Endpoint::Update,
        "/{ds}/sources" if get => Endpoint::Query,
        "/{ds}/sources" => Endpoint::Update,
        "/$/jobs/{ds}" | "/$/jobs/{ds}/{id}" if get => Endpoint::Query,
        "/$/git-sync/{ds}/remotes/{remote}/runs/{id}" => Endpoint::Query,
        "/$/jobs/{ds}"
        | "/$/jobs/{ds}/claim"
        | "/$/jobs/{ds}/{id}/renew"
        | "/$/jobs/{ds}/{id}/publish"
        | "/$/jobs/{ds}/{id}/fail"
        | "/$/jobs/{ds}/{id}/cancel"
        | "/$/jobs/{ds}/{id}/retry"
        | "/$/git-sync/{ds}/remotes/{remote}/sync" => Endpoint::Update,
        "/{ds}/get" => Endpoint::GspR,
        "/{ds}/data" | "/{ds}/{*graph}" if get => Endpoint::GspR,
        "/{ds}/data" | "/{ds}/{*graph}" => Endpoint::GspRw,
        "/{ds}/upload"
        | "/{ds}/mappings/{name}/run"
        | "/$/sources/{ds}/load"
        | "/$/sources/{ds}/manifests/{commit}/reload"
        | "/$/resources/{id}/versions/{version}/bundle/{ds}" => Endpoint::Upload,
        "/$/sources/{ds}/manifests/{commit}" => Endpoint::Query,
        "/$/resources/{id}/versions/{version}/lock/propose/{ds}" | "/$/resources/{id}/mint/{ds}" => Endpoint::Update,
        "/{ds}/patch" => Endpoint::Patch,
        "/api/v1/datasets/{ds}/replication"
        | "/api/v1/datasets/{ds}/replication/commits"
        | "/api/v1/datasets/{ds}/replication/captures"
        | "/api/v1/datasets/{ds}/replication/captures/{id}"
        | "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}"
        | "/api/v1/datasets/{ds}/settings/replication" => Endpoint::Replication,
        "/{ds}/shacl" => Endpoint::Shacl,
        "/{ds}/shex" => Endpoint::Shex,
        "/{ds}/diff" | "/{ds}/changes" | "/{ds}/history" => Endpoint::Diff,
        // a diff of axioms reads the history, as the diff of triples does
        "/$/ontology/{ds}/diff" => Endpoint::Diff,
        "/{ds}" => {
            let ct = media_type(headers);
            if has_param(uri, "update") || ct == "application/sparql-update" {
                Endpoint::Update
            } else if *method == Method::POST
                && (ct == sparkles::patch::MEDIA_TYPE || ct == sparkles::patch::MEDIA_TYPE_BINARY)
            {
                Endpoint::Patch
            } else if has_param(uri, "query")
                || ct == "application/sparql-query"
                // the body may hold `update=`: `dataset_root` re-checks
                || (*method == Method::POST && ct == "application/x-www-form-urlencoded")
            {
                Endpoint::Query
            } else if get || *method == Method::OPTIONS {
                Endpoint::GspR
            } else {
                Endpoint::GspRw
            }
        }
        r if r.contains("{ds}") => match need(route, method, uri, headers) {
            Some(Need::Dataset(Level::Read | Level::Write)) => Endpoint::Info,
            _ => return None,
        },
        _ => return None,
    })
}

/// Routes that read or change the whole dataset at once (statistics, index status,
/// reasoning diagnostics, backups, validation, prefix changes), which a caller limited to
/// some graphs may not use.
pub fn whole_dataset(route: &str, method: &Method) -> bool {
    let get = matches!(*method, Method::GET | Method::HEAD);
    match route {
        "/$/stats/{ds}"
        | "/$/reason/{ds}/diagnostics"
        | "/$/vector/{ds}"
        | "/$/vector/{ds}/{name}/recall"
        | "/{ds}/shacl"
        | "/{ds}/shex"
        // result keys and counts would reveal triples of hidden graphs
        | "/$/validation/{ds}/timeline"
        | "/$/validation/{ds}/results"
        | "/$/validation/{ds}/backfill"
        | "/$/validation/{ds}/introduced"
        | "/api/v1/datasets/{ds}/replication"
        | "/api/v1/datasets/{ds}/replication/commits"
        | "/api/v1/datasets/{ds}/replication/captures"
        | "/api/v1/datasets/{ds}/replication/captures/{id}"
        | "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}"
        | "/api/v1/datasets/{ds}/settings/replication" => true,
        "/$/reason/{ds}"
        | "/$/reason/{ds}/query"
        | "/$/text/{ds}"
        | "/$/geo/{ds}"
        | "/$/vector/{ds}/{name}"
        | "/api/v1/datasets/{ds}/backups"
        | "/api/v1/datasets/{ds}/backups/{repo}/{backup}"
        | "/$/history/{ds}"
        | "/$/rdfs/{ds}"
        | "/$/quota/{ds}"
        | "/$/compaction/{ds}"
        | "/$/tiering/{ds}" => get,
        "/{ds}/prefixes" => !get,
        _ => false,
    }
}

/// The origin of `public_url`, or else the request's own (`X-Forwarded-Proto` or either
/// scheme, and `Host`).
fn own_origin(origin: &str, h: &HeaderMap, public_url: Option<&str>) -> bool {
    if let Some(u) = public_url {
        return origin.eq_ignore_ascii_case(u.trim_end_matches('/'));
    }
    let Some(host) = h.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !rest.eq_ignore_ascii_case(host) {
        return false;
    }
    match h
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|p| {
            p.split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        }) {
        Some(p) => p == scheme,
        // without the header the scheme is unknown (TLS may end at a proxy)
        None => scheme == "http" || scheme == "https",
    }
}

/// OWASP's origin verification with standard headers: an `Origin` that is neither the
/// server's own nor an allowed CORS origin, or else a cross-site `Sec-Fetch-Site` (an
/// allowed origin's pages are cross-site too).
pub(super) fn cross_origin(
    h: &HeaderMap,
    allowed: impl Fn(&str) -> bool,
    public_url: Option<&str>,
) -> bool {
    let origin = h.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if origin.is_some_and(&allowed) {
        return false;
    }
    if h.get("sec-fetch-site").is_some_and(|v| v == "cross-site") {
        return true;
    }
    origin.is_some_and(|o| !own_origin(o, h, public_url))
}

/// Whether a browser may have sent the request. A browser attaches a client certificate
/// by itself, so its requests need the CSRF token, while a program that chose to present
/// one does not. No page can remove all of these headers from its requests.
fn from_browser(h: &HeaderMap) -> bool {
    [
        header::ORIGIN.as_str(),
        header::REFERER.as_str(),
        header::COOKIE.as_str(),
        "sec-fetch-site",
        "sec-fetch-mode",
        "sec-fetch-dest",
    ]
    .iter()
    .any(|n| h.contains_key(*n))
        || h.get(header::USER_AGENT)
            .is_some_and(|v| v.as_bytes().starts_with(b"Mozilla/"))
}

/// Whether a request of `method` that needs `need` passes the origin gate only when it
/// comes from the server's own pages (or an allowed origin): unsafe methods, and
/// anything needing `write`, `admin` or `server-admin`.
fn origin_gated(method: &Method, need: Need) -> bool {
    !safe(method)
        || matches!(
            need,
            Need::Dataset(Level::Write | Level::Admin) | Need::Server(ServerPerm::ServerAdmin)
        )
}

/// The `Host` of a request (`:authority` over HTTP/2).
fn host_of(req: &Request) -> Option<&str> {
    match req.headers().get(header::HOST) {
        // not text: no name it is known by
        Some(v) => Some(v.to_str().unwrap_or("")),
        None => req.uri().authority().map(|a| a.as_str()),
    }
}

/// With trusted proxy headers accepted from a local peer (a loopback address or the Unix
/// socket), a request that carries them must name a `Host` the server is known by: an IP
/// address, `localhost`, `--host`, a `--public-host` name or the host of
/// `server.public_url`. Otherwise a web page that rebinds its DNS name to the server (or
/// to the proxy in front of it) could send its own `Remote-User`; `421`.
#[cfg(feature = "auth")]
fn local_proxy_gate(
    st: &AppState,
    policy: &super::policy::Policy,
    peer: Option<&super::Peer>,
    req: &Request,
) -> Option<Response> {
    let px = policy.proxy.as_ref()?;
    let local = match peer? {
        super::Peer::Unix => true,
        super::Peer::Tcp(a) | super::Peer::Tls(a, _) => a.ip().to_canonical().is_loopback(),
    };
    if !local || !px.has_headers(req.headers()) || !px.trusted.trusts(peer) {
        return None;
    }
    let host = host_of(req)?;
    let public = policy
        .public_url
        .as_deref()
        .and_then(|u| reqwest::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_string));
    let known = st.hosts.allows(host)
        || public.is_some_and(|p| {
            crate::exposure::Hosts::new("unix", &[p]).is_ok_and(|h| h.allows(host))
        });
    (!known).then(|| {
        json_error(
            StatusCode::MISDIRECTED_REQUEST,
            &format!(
                "this server does not take proxy identity headers for host '{host}' (it \
                 answers IP addresses, localhost, --host and --public-host names, and the \
                 host of server.public_url)"
            ),
        )
    })
}

/// Without auth every caller is the local principal, so the only thing between a web
/// page and the server's data is the browser: refuse a `Host` the server is not known
/// by (DNS rebinding, `421`), and the requests the origin gate refuses with auth
/// (`403`). Clients that are not browsers (the CLI, curl, other servers) send no
/// `Origin` or `Sec-Fetch-Site` and pass.
fn open_gate(st: &AppState, req: &Request) -> Option<Response> {
    if let Some(host) = host_of(req)
        && !st.hosts.allows(host)
    {
        let msg = format!(
            "this server does not answer for host '{host}' (without --auth-config it \
             answers IP addresses, localhost, --host and --public-host names)"
        );
        return Some(json_error(StatusCode::MISDIRECTED_REQUEST, &msg));
    }
    let route = req.extensions().get::<MatchedPath>()?.as_str();
    let need = need(route, req.method(), req.uri(), req.headers())
        .unwrap_or(Need::Server(ServerPerm::ServerAdmin));
    if (route == "/{ds}/live/ws" || origin_gated(req.method(), need))
        && cross_origin(req.headers(), |o| super::api::cors_allowed(st, o), None)
    {
        return Some(json_error(
            StatusCode::FORBIDDEN,
            "cross-origin request refused",
        ));
    }
    None
}

/// Why the auth layer refused a request (metric label `kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    Unauthenticated,
    Forbidden,
    Hidden,
    CrossOrigin,
    Csrf,
    NotInteractive,
}

impl Denied {
    pub const ALL: [Denied; 6] = [
        Denied::Unauthenticated,
        Denied::Forbidden,
        Denied::Hidden,
        Denied::CrossOrigin,
        Denied::Csrf,
        Denied::NotInteractive,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Denied::Unauthenticated => "unauthenticated",
            Denied::Forbidden => "forbidden",
            Denied::Hidden => "hidden",
            Denied::CrossOrigin => "cross_origin",
            Denied::Csrf => "csrf",
            Denied::NotInteractive => "not_interactive",
        }
    }
}

/// What the auth layer reports to `obs` through the response extensions.
#[derive(Clone, Debug, Default)]
pub struct AuthReport {
    /// log name of the principal (`None`: auth disabled, or authentication failed)
    pub principal: Option<String>,
    /// `none`, `basic`, `bearer`, `session` or `proxy`
    pub scheme: Option<&'static str>,
    pub denied: Option<Denied>,
    /// `invalid`, `expired`, `malformed`, `busy`, `not_allowed`, `changed`
    pub error: Option<&'static str>,
}

pub fn json_error(status: StatusCode, msg: &str) -> Response {
    let body = json!({ "error": msg });
    let mut r = (status, axum::Json(body.clone())).into_response();
    // the error gets the request id like every other error body
    r.extensions_mut().insert(crate::http::ErrorJson(body));
    r
}

/// The `503` of a request whose authentication kept overlapping authority changes.
/// Retrying is safe, and the refusal spends none of the address's failure budget.
pub fn authority_changed_response() -> Response {
    let body = json!({
        "error": "authorization changed during authentication; retry the request",
        "code": "authority-changed",
    });
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body.clone())).into_response();
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    r.extensions_mut().insert(crate::http::ErrorJson(body));
    r
}

/// [`authority_changed_response`], counted as a `changed` authentication failure.
#[cfg(feature = "auth")]
fn authority_changed(auth: &super::Auth) -> Response {
    auth.count_failure(super::policy::AuthError {
        scheme: "session",
        failure: super::policy::Failure::Changed,
    });
    with_report(
        authority_changed_response(),
        AuthReport {
            principal: None,
            scheme: None,
            denied: None,
            error: Some(super::policy::Failure::Changed.as_str()),
        },
    )
}

/// `WWW-Authenticate` challenges of a 401. `Basic` is left out for script fetches (no
/// browser login dialog over the UI) and when no user can sign in with a password.
/// `bearer_params` are more auth-params of the `Bearer` challenge (`, k="v"`), such as
/// the `resource_metadata` of `/mcp`.
fn challenges(
    realm: &str,
    h: &HeaderMap,
    bearer_error: Option<&str>,
    basic: bool,
    bearer_params: &str,
) -> Vec<HeaderValue> {
    let mut out = Vec::new();
    let bearer = match bearer_error {
        None => format!("Bearer realm=\"{realm}\"{bearer_params}"),
        Some(d) => format!(
            "Bearer realm=\"{realm}\", error=\"invalid_token\", error_description=\"{d}\"{bearer_params}"
        ),
    };
    out.extend(HeaderValue::from_str(&bearer).ok());
    let script = h
        .get("sec-fetch-mode")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|m| matches!(m, "cors" | "same-origin" | "no-cors"));
    if basic && !script {
        out.extend(
            HeaderValue::from_str(&format!("Basic realm=\"{realm}\", charset=\"UTF-8\"")).ok(),
        );
    }
    out
}

fn unauthorized(
    realm: &str,
    h: &HeaderMap,
    msg: &str,
    bearer_error: Option<&str>,
    basic: bool,
    bearer_params: &str,
) -> Response {
    let mut r = json_error(StatusCode::UNAUTHORIZED, msg);
    for c in challenges(realm, h, bearer_error, basic, bearer_params) {
        r.headers_mut().append(header::WWW_AUTHENTICATE, c);
    }
    r
}

fn with_report(mut r: Response, report: AuthReport) -> Response {
    r.extensions_mut().insert(report);
    r
}

/// The view that a view management request names (`PUT` or `DELETE` of
/// `/$/views/{ds}/{name}`, `POST /$/views/{ds}/{name}/rebuild`), when `route` is one.
fn managed_view(route: &str, method: &Method, path: &str) -> Option<String> {
    let mut segments = path.rsplit('/');
    let name = match route {
        "/$/views/{ds}/{name}" if !matches!(*method, Method::GET | Method::HEAD) => {
            segments.next()?
        }
        "/$/views/{ds}/{name}/rebuild" => segments.nth(1)?,
        _ => return None,
    };
    Some(
        percent_encoding::percent_decode_str(name)
            .decode_utf8_lossy()
            .into_owned(),
    )
}

/// A 403 (from the middleware, or a handler's own check).
pub fn forbidden(p: &Principal, msg: &str) -> Response {
    forbidden_as(p, msg, Denied::Forbidden)
}

fn forbidden_as(p: &Principal, msg: &str, kind: Denied) -> Response {
    let mut r = json_error(StatusCode::FORBIDDEN, msg);
    if p.scheme == Scheme::Bearer
        && let Ok(v) = HeaderValue::from_str("Bearer error=\"insufficient_scope\"")
    {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    with_report(r, report_of(p, Some(kind)))
}

/// The `403` of an OIDC access token whose `sparkles:` scopes do not cover an operation
/// its grants allow (RFC 6750 §3.1): `scope` names the scope to ask for, and the
/// challenge names the metadata of `/mcp`, as the MCP authorization spec asks.
#[cfg(all(feature = "auth", feature = "mcp"))]
pub fn insufficient_scope(p: &Principal, public_url: &str, scope: &str, msg: &str) -> Response {
    let mut r = json_error(StatusCode::FORBIDDEN, msg);
    if let Ok(v) = HeaderValue::from_str(&super::oauth::insufficient_scope(public_url, scope, msg))
    {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    with_report(r, report_of(p, Some(Denied::Forbidden)))
}

fn report_of(p: &Principal, denied: Option<Denied>) -> AuthReport {
    AuthReport {
        principal: p.log_name(),
        scheme: Some(p.scheme.as_str()),
        denied,
        error: None,
    }
}

/// For a handler that learns its operation from the body (`POST /{ds}` with a form):
/// the answer the middleware gives a caller below `lvl` on `ds`, or `None` when the
/// caller has it. The same responses as the route table's: 401 to anonymous, the
/// handlers' 404 when the dataset is hidden or missing, else 403.
pub fn dataset_denial(
    st: &AppState,
    p: &Principal,
    headers: &HeaderMap,
    ds: &str,
    lvl: Level,
    e: Endpoint,
) -> Option<Response> {
    let have = p.level(ds);
    if p.level_at(ds, e).is_some_and(|h| h >= lvl) {
        return None;
    }
    if p.is_anonymous() {
        return Some(authentication_required(st, p, headers));
    }
    if have.is_none() || !st.declared(ds) {
        let r = json_error(StatusCode::NOT_FOUND, &format!("no such dataset: /{ds}"));
        return Some(with_report(r, report_of(p, Some(Denied::Hidden))));
    }
    Some(forbidden(p, &denial_message(ds, lvl, e, have)))
}

/// The 403 of a caller below `lvl` on `ds` through endpoint `e`: the endpoint is named
/// when another endpoint would have given the level.
fn denial_message(ds: &str, lvl: Level, e: Endpoint, have: Option<Level>) -> String {
    if have.is_some_and(|h| h >= lvl) {
        format!("the {} endpoint of /{ds} is not allowed", e.as_str())
    } else {
        format!("{} access to /{ds} required", lvl.as_str())
    }
}

/// The `401` with the server's challenges, for an anonymous caller that must sign in
/// (the MCP endpoint, when anonymous callers can read no dataset).
pub fn authentication_required(st: &AppState, p: &Principal, headers: &HeaderMap) -> Response {
    authentication_required_with(st, p, headers, "")
}

/// Request extension attached by the router indicating whether that router composition
/// mounted `/mcp`. Derived from router assembly rather than [`AppState`] so a core-only
/// router sharing the same state with an MCP-enabled router never advertises `/mcp`.
#[derive(Clone, Copy, Debug, Default)]
pub struct McpEndpointMounted(pub bool);

/// [`authentication_required`] at `/mcp`: when the endpoint is an OAuth protected
/// resource, the `Bearer` challenge names its metadata and the scope to ask for
/// (RFC 9728 §5.1).
#[cfg(feature = "mcp")]
pub fn mcp_authentication_required(st: &AppState, p: &Principal, headers: &HeaderMap) -> Response {
    #[cfg(feature = "auth")]
    let params = st
        .auth
        .as_ref()
        .and_then(|a| protected_resource(&a.policy(), true))
        .map(|(public, _)| super::oauth::bearer_params(&public, true))
        .unwrap_or_default();
    #[cfg(not(feature = "auth"))]
    let params = String::new();
    authentication_required_with(st, p, headers, &params)
}

fn authentication_required_with(
    st: &AppState,
    p: &Principal,
    headers: &HeaderMap,
    bearer_params: &str,
) -> Response {
    #[cfg(feature = "auth")]
    let (realm, basic) = match &st.auth {
        Some(a) => {
            let policy = a.policy();
            (policy.realm.clone(), policy.has_users())
        }
        None => ("sparkles".to_string(), false),
    };
    #[cfg(not(feature = "auth"))]
    let (realm, basic) = {
        let _ = st;
        ("sparkles".to_string(), false)
    };
    let r = unauthorized(
        &realm,
        headers,
        "authentication required",
        None,
        basic,
        bearer_params,
    );
    with_report(r, report_of(p, Some(Denied::Unauthenticated)))
}

/// `server.public_url` and the OIDC issuer when `/mcp` is an OAuth protected
/// resource on the router serving the request: `/mcp` must be mounted on that router
/// (`mcp_mounted`) and the policy must have an `[oidc]` provider, which requires
/// `server.public_url`. The URLs built from it never come from forwarded headers.
#[cfg(feature = "auth")]
pub fn protected_resource(
    policy: &super::policy::Policy,
    mcp_mounted: bool,
) -> Option<(String, String)> {
    if !mcp_mounted {
        return None;
    }
    Some((
        policy.public_url.clone()?,
        policy.oidc.as_ref()?.issuer.clone(),
    ))
}

/// The `{ds}` segment of the request path.
fn ds_of(route: &str, uri: &Uri) -> Option<String> {
    let pos = route.split('/').position(|s| s == "{ds}")?;
    let seg = uri.path().split('/').nth(pos)?;
    Some(
        percent_encoding::percent_decode_str(seg)
            .decode_utf8_lossy()
            .into_owned(),
    )
}

/// Whether a request goes to the direct Graph Store names of a dataset that serves them
/// read-only (`serve --gsp-direct-naming=NAME=read`). The handler answers every write
/// with a `405`, so the request needs only read, as a refused method of `/{ds}/patch` does.
#[cfg(feature = "auth")]
fn direct_read_only(st: &AppState, route: &str, uri: &Uri) -> bool {
    route == "/{ds}/{*graph}"
        && ds_of(route, uri).is_some_and(|ds| {
            ds != "$" && st.gsp_direct_naming.mode(&ds) == Some(crate::state::DirectMode::Read)
        })
}

/// The CSRF header of ambient principals.
pub const CSRF_HEADER: &str = "x-sparkles-csrf";

/// Replication data routes subject to independent peer authentication and non-anonymous
/// enforcement (spec F10 §4.8, R13, P1-1).
fn is_replication_data_route(route: &str) -> bool {
    matches!(
        route,
        "/api/v1/datasets/{ds}/replication"
            | "/api/v1/datasets/{ds}/replication/commits"
            | "/api/v1/datasets/{ds}/replication/captures"
            | "/api/v1/datasets/{ds}/replication/captures/{id}"
            | "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}"
            | "/api/v1/datasets/{ds}/settings/replication"
    )
}

/// Authenticate, then authorize against the route table (see the module docs).
pub async fn middleware(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    #[cfg(feature = "auth")]
    if let Some(auth) = st.auth.clone() {
        let id = req
            .headers()
            .get(&crate::obs::X_REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mut resp = enforce(&st, &auth, req, next).await;
        crate::http::add_request_id(&mut resp, id);
        return resp;
    }
    if let Some(mut r) = open_gate(&st, &req) {
        let id = req
            .headers()
            .get(&crate::obs::X_REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        crate::http::add_request_id(&mut r, id);
        return r;
    }
    // Enforce static mTLS peer allowlist on replication data routes independently of the
    // open-server fallback when `--tls-client-ca` / `--peer-roster-file` / `[[peers]]` is
    // configured (spec F10 §4.8, §13.1, P1-1). Ordinary non-replication routes keep open
    // TLS behavior.
    let matched_route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string());
    if let Some(route) = matched_route.as_deref()
        && is_replication_data_route(route)
        && st.replication.peer_auth_enforced()
    {
        let id = req
            .headers()
            .get(&crate::obs::X_REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let peer = req
            .extensions()
            .get::<axum::extract::ConnectInfo<super::Peer>>()
            .map(|c| c.0.clone());
        let Some(spki) = peer.as_ref().and_then(super::Peer::client_spki_sha256) else {
            let mut r = json_error(
                StatusCode::UNAUTHORIZED,
                "replication requires an authenticated peer client certificate",
            );
            crate::http::add_request_id(&mut r, id);
            return r;
        };
        let Some(matched_peer) = st.replication.lookup_peer(&spki) else {
            let mut r = json_error(
                StatusCode::UNAUTHORIZED,
                "client certificate is not in the replication peer roster",
            );
            crate::http::add_request_id(&mut r, id);
            return r;
        };
        let p = Principal::mtls_peer(&matched_peer.node_id, &matched_peer.datasets);
        let ds = ds_of(route, req.uri()).unwrap_or_default();
        if p.level_at(&ds, Endpoint::Replication)
            .is_none_or(|h| h < Level::Read)
        {
            let mut r = json_error(
                StatusCode::FORBIDDEN,
                &format!(
                    "replication peer '{}' is not permitted for /{ds}",
                    matched_peer.node_id
                ),
            );
            crate::http::add_request_id(&mut r, id);
            return r;
        }
        return authorized(&st, p, req, next).await;
    }
    authorized(&st, Principal::local(), req, next).await
}

// Only a request that passed the route, method, endpoint and branch checks
// may cause recovery. Public probes and separately authenticated webhooks
// never acquire a store here.
async fn authorized(st: &Arc<AppState>, p: Principal, mut req: Request, next: Next) -> Response {
    let mut lease = None;
    if st.residency.enabled()
        && st.phase() == crate::obs::Phase::Ready
        && let Some(route) = req.extensions().get::<MatchedPath>().map(|m| m.as_str())
        && route != "/$/ready/{ds}"
        && matches!(
            need(route, req.method(), req.uri(), req.headers()),
            Some(Need::Dataset(_) | Need::Server(ServerPerm::ServerAdmin))
        )
        && let Some(name) = ds_of(route, req.uri())
        && !(route == "/$/datasets/{ds}"
            && req.method() == Method::DELETE
            && st.catalog.refusal(&name).is_some())
    {
        // Forms resolve the query, body and session branch together. Only
        // their handler can authorize the resulting target for Update.
        let branch = match route {
            "/$/forms/{ds}/check" | "/$/forms/{ds}/save" => None,
            _ => req
                .extensions()
                .get::<crate::http::branches::SelectedBranch>()
                .map(|b| b.0.as_str()),
        };
        let admitted = st.admit_authorized(&name, branch, &p, req.uri()).await;
        match admitted {
            Err(error) => return error.into_response(),
            Ok(held) => lease = held,
        }
        // Management must take exclusive ownership in the handler.
        if matches!(
            route,
            "/$/datasets/{ds}/rename" | "/api/v1/datasets/{ds}/replication/reseed"
        ) || (route == "/$/datasets/{ds}" && req.method() == Method::DELETE)
            || route.ends_with("/restore")
        {
            lease = None;
        }
    }
    mark_stored_run(st, &p, &mut req);
    req.extensions_mut().insert(p);
    let response = next.run(req).await;
    match lease {
        Some(lease) => lease.hold(response),
        None => response,
    }
}

/// Mark a `POST /{ds}/queries/{name}` with the kind of the definition that `p` resolves
/// in the catalog of the branch the request chose, for the version in its URI and the
/// owner it names, so that the rate limiter and the
/// memory admission behind this layer charge a stored update as an update and the run
/// refuses a definition of the other kind ([`crate::ratelimit::StoredRun`]). A name
/// that resolves to nothing is marked as a query.
fn mark_stored_run(st: &AppState, p: &Principal, req: &mut Request) {
    if req.method() != Method::POST {
        return;
    }
    let route = req.extensions().get::<MatchedPath>().map(|m| m.as_str());
    if route != Some("/{ds}/queries/{name}") {
        return;
    }
    let path = req.uri().path();
    let mut segs = path.rsplitn(3, '/');
    let (Some(name), Some(_), Some(ds)) = (segs.next(), segs.next(), segs.next()) else {
        return;
    };
    let decode = |s: &str| {
        percent_encoding::percent_decode_str(s)
            .decode_utf8_lossy()
            .into_owned()
    };
    let (ds, name) = (decode(ds.trim_start_matches('/')), decode(name));
    let ds = super::split_branch(&ds).0.to_string();
    let (version, owner) = crate::http::queries::run_target(req.uri(), req.headers());
    // resolved on the branch the request chose, as the run does
    let writes = crate::http::selected_dataset(st, &ds).is_some_and(|open| {
        crate::http::queries::resolve_run(st, &open, p, &name, version, owner.as_deref())
            .is_some_and(|s| s.definition.kind == sparkles::stored::DefKind::Update)
    });
    req.extensions_mut()
        .insert(crate::ratelimit::StoredRun { writes });
}

#[cfg(feature = "auth")]
async fn enforce(st: &Arc<AppState>, auth: &super::Auth, mut req: Request, next: Next) -> Response {
    use super::policy::{AUTH_ATTEMPTS, Failure, VerifyBudget, authority_backoff};
    use std::sync::atomic::Ordering;
    let Some(route) = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string())
    else {
        // unmatched: the router's 404, no dataset involved
        return next.run(req).await;
    };
    let span = tracing::Span::current();
    let count = |kind: Denied| {
        auth.metrics.denied[Denied::ALL.iter().position(|d| *d == kind).unwrap_or(0)]
            .fetch_add(1, Ordering::Relaxed);
    };
    let deny = |kind: Denied, r: Response, p: &Principal| {
        count(kind);
        with_report(r, report_of(p, Some(kind)))
    };
    // 1. peer
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<super::Peer>>()
        .map(|c| c.0.clone());
    // a rostered replication peer's certificate stands for the peer, whatever names the
    // `[tls]` table would read from it
    let rostered = peer
        .as_ref()
        .and_then(super::Peer::client_spki_sha256)
        .and_then(|spki| st.replication.lookup_peer(&spki));
    let auth_peer = match &rostered {
        Some(_) => peer.as_ref().map(super::Peer::without_cert),
        None => peer.clone(),
    };
    let admission = req
        .extensions()
        .get::<crate::ratelimit::Admission>()
        .cloned();
    let client = req
        .extensions()
        .get::<crate::ratelimit::ClientAddr>()
        .map(|c| c.0.network());
    // 2. authenticate. Include every policy-dependent gate, including the local
    // proxy and OAuth audience checks, in the same before/after generation
    // handshake. An authentication that overlaps an authority change runs again
    // against the current state: its answer under the old state, a success or a
    // refusal, is never used.
    // The login handler continues with the same budget of password verifications.
    let budget = VerifyBudget::default();
    req.extensions_mut().insert(budget.clone());
    let mut attempt = 0;
    let (epoch, policy, authed) = loop {
        if attempt > 0 {
            authority_backoff(attempt).await;
        }
        attempt += 1;
        let last = attempt >= AUTH_ATTEMPTS;
        let epoch = st.access_epoch();
        if epoch & 1 != 0 {
            if last {
                return authority_changed(auth);
            }
            continue;
        }
        let policy = auth.policy();
        // Admission already selected the trusted proxies and limits. Never
        // authenticate under a newer policy with that earlier admission.
        if !crate::reload::current_request(st) {
            return authority_changed(auth);
        }
        let realm = policy.realm.as_str();
        let basic = policy.has_users();
        // at `/mcp` as an OAuth protected resource, the resource identifier is an
        // accepted audience, and a 401 names the metadata
        let mcp_mounted = req
            .extensions()
            .get::<McpEndpointMounted>()
            .is_some_and(|m| m.0);
        let oauth_public = (mcp_mounted && route == super::oauth::MCP_PATH)
            .then(|| protected_resource(&policy, mcp_mounted))
            .flatten()
            .map(|(public, _)| public);
        let resource = oauth_public.as_deref().map(super::oauth::resource);
        let bearer_params = oauth_public
            .as_deref()
            .map(|p| super::oauth::bearer_params(p, false))
            .unwrap_or_default();
        // identity headers from a local proxy (loopback or the Unix socket) can also
        // come from a web page that rebinds its DNS name to the server: they need a
        // known `Host`
        if let Some(r) = local_proxy_gate(st, &policy, peer.as_ref(), &req) {
            count(Denied::Forbidden);
            return with_report(
                r,
                AuthReport {
                    principal: None,
                    scheme: Some("proxy"),
                    denied: Some(Denied::Forbidden),
                    error: None,
                },
            );
        }
        let result = auth
            .authenticate(
                req.headers(),
                auth_peer.as_ref(),
                admission.as_ref(),
                client.as_ref(),
                resource.as_deref(),
                Some(&budget),
            )
            .await;
        // An ordinary query must not attach a post-change generation to grants from
        // before the change, nor refuse credentials the change made valid.
        let changed = match &result {
            Err(e) if e.failure == Failure::Changed => true,
            // decided before any credential was looked at
            Err(e) if matches!(e.failure, Failure::Limited | Failure::Busy) => false,
            // A token or session revoked after its record was copied is refused like
            // one revoked before. Revocation and this check take the same store
            // mutex, so a revocation is either seen here or ordered after acceptance.
            // The next attempt looks the credential up again and fails as revoked.
            Ok(a) => auth.epoch() != epoch || !auth.credential_live(&a.principal),
            _ => auth.epoch() != epoch,
        };
        if changed {
            if last {
                return authority_changed(auth);
            }
            continue;
        }
        let authed = match result {
            Ok(a) => a,
            Err(mut e) => {
                // credentials that were checked and failed (not a busy check, this limit's
                // refusal, or a proxy identity that is not admitted)
                let failed = matches!(
                    e.failure,
                    Failure::Malformed | Failure::Invalid | Failure::Expired
                );
                // an address without failures left has its unknown tokens refused like its
                // password checks
                let exhausted = failed && admission.as_ref().is_some_and(|a| a.exhausted());
                if exhausted {
                    e.failure = Failure::Limited;
                }
                auth.count_failure(e);
                span.record("principal", "-");
                span.record("auth", e.scheme);
                let mut r = match e.failure {
                    // the address spent its failures: the pre-authentication limit's 429
                    Failure::Limited => match &admission {
                        Some(a) => a.refusal(),
                        None => json_error(StatusCode::TOO_MANY_REQUESTS, "too many failures"),
                    },
                    Failure::Busy => {
                        let mut r =
                            json_error(StatusCode::SERVICE_UNAVAILABLE, "authentication busy");
                        r.headers_mut()
                            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                        r
                    }
                    // the identity provider's keys could not be fetched to check a JWT
                    Failure::Idp => {
                        let mut r = json_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "identity provider unavailable",
                        );
                        r.headers_mut()
                            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                        r
                    }
                    Failure::NotAllowed => {
                        if matches!(
                            need(&route, req.method(), req.uri(), req.headers()),
                            Some(Need::Public)
                        ) {
                            // public routes stay reachable (the UI shell, health, login)
                            let a = auth.anonymous_principal();
                            span.record("principal", "anonymous");
                            req.extensions_mut().insert(a);
                            return next.run(req).await;
                        }
                        count(Denied::Forbidden);
                        json_error(StatusCode::FORBIDDEN, "user not allowed")
                    }
                    Failure::Expired => unauthorized(
                        realm,
                        req.headers(),
                        "token expired",
                        Some("token expired"),
                        basic,
                        &bearer_params,
                    ),
                    _ => unauthorized(
                        realm,
                        req.headers(),
                        "invalid credentials",
                        Some("invalid credentials"),
                        basic,
                        &bearer_params,
                    ),
                };
                if failed && !exhausted {
                    r.extensions_mut().insert(crate::ratelimit::AuthFailed);
                }
                return with_report(
                    r,
                    AuthReport {
                        principal: None,
                        scheme: Some(e.scheme),
                        denied: None,
                        error: Some(e.failure.as_str()),
                    },
                );
            }
        };
        break (epoch, policy, authed);
    };
    let realm = policy.realm.as_str();
    let basic = policy.has_users();
    // grants are checked on the branch the request chose
    let branch = req
        .extensions()
        .get::<crate::http::branches::SelectedBranch>()
        .map(|b| b.0.clone());
    // Static mTLS peer authentication for replication (spec F10 §4.8): if no explicit
    // credential authenticated the caller and the TLS handshake verified a client
    // certificate whose leaf SPKI SHA-256 is in the hot-reloadable peer roster, bind a
    // read-only `replication`-endpoint principal for the peer's allowed datasets.
    let base_principal = if authed.principal.is_anonymous()
        && let Some(matched_peer) = rostered
    {
        Principal::mtls_peer(&matched_peer.node_id, &matched_peer.datasets)
    } else {
        authed.principal
    };
    let p = base_principal
        .on_branch(branch.as_deref())
        .with_guard(st.graphrag_guard.clone(), epoch);
    let clear = authed.clear_cookie.then(|| {
        auth.cookie_mode(req.headers())
            .set(super::SESSION_COOKIE, "", 0)
    });
    let finish = |mut r: Response| {
        if let Some(c) = &clear {
            r.headers_mut().append(header::SET_COOKIE, c.clone());
            // an invalid session cookie is a failed authentication, though not refused
            r.extensions_mut().insert(crate::ratelimit::AuthFailed);
        }
        r
    };
    // a refused origin or CSRF token on an auth route (a login, a token, a device
    // approval) is a failed authentication too
    let auth_route = route.starts_with("/$/auth/");
    let csrf_failed = |mut r: Response| {
        if auth_route {
            r.extensions_mut().insert(crate::ratelimit::AuthFailed);
        }
        r
    };
    if let Some(n) = p.log_name() {
        span.record("principal", n.as_str());
    }
    span.record("auth", p.scheme.as_str());

    // what the route needs
    let method = req.method().clone();
    let need = need(&route, &method, req.uri(), req.headers())
        .unwrap_or(Need::Server(ServerPerm::ServerAdmin));
    // a write to a read-only direct endpoint is refused by its handler, so it needs read
    let direct_read = direct_read_only(st, &route, req.uri());
    let need = match need {
        Need::Dataset(Level::Write) if direct_read => Need::Dataset(Level::Read),
        n => n,
    };

    // 3. CSRF gates: (a) the origin, (b) the synchronizer token of ambient principals
    if (route == "/{ds}/live/ws" || origin_gated(&method, need))
        && cross_origin(
            req.headers(),
            |o| super::api::cors_allowed(st, o),
            policy.public_url.as_deref(),
        )
    {
        let r = json_error(StatusCode::FORBIDDEN, "cross-origin request refused");
        return finish(csrf_failed(deny(Denied::CrossOrigin, r, &p)));
    }
    if (!safe(&method) || writes_on_read(&route, req.uri()))
        && p.is_ambient()
        && (p.kind != super::Kind::Cert || from_browser(req.headers()))
        && !cli_grant_route(&route)
    {
        let sent = req
            .headers()
            .get(CSRF_HEADER)
            .map(|v| v.as_bytes())
            .unwrap_or_default();
        let want = p.info.csrf.as_deref().unwrap_or("");
        if want.is_empty() || !super::crypto::ct_eq(sent, want.as_bytes()) {
            let r = json_error(StatusCode::FORBIDDEN, "CSRF token missing or invalid");
            return finish(csrf_failed(deny(Denied::Csrf, r, &p)));
        }
    }

    // 4.–6. decide
    let unauth = |h: &HeaderMap| unauthorized(realm, h, "authentication required", None, basic, "");
    if let Need::Server(perm) = need
        && !p.has(perm)
    {
        if p.is_anonymous() {
            return finish(deny(Denied::Unauthenticated, unauth(req.headers()), &p));
        }
        count(Denied::Forbidden);
        let msg = format!("{} permission required", perm.as_str());
        return finish(forbidden(&p, &msg));
    }
    match need {
        Need::Public | Need::Caller | Need::Server(_) => {}
        Need::Authed => {
            if p.is_anonymous() {
                return finish(deny(Denied::Unauthenticated, unauth(req.headers()), &p));
            }
        }
        Need::Interactive => {
            if p.is_anonymous() {
                return finish(deny(Denied::Unauthenticated, unauth(req.headers()), &p));
            }
            if !p.is_interactive() {
                count(Denied::NotInteractive);
                return finish(forbidden_as(
                    &p,
                    "this action requires signing in to the web UI",
                    Denied::NotInteractive,
                ));
            }
        }
        Need::Dataset(lvl) => {
            // Replication data routes never admit anonymous callers even when the policy
            // grants anonymous dataset read access (spec F10 §4.8, R13, P1-1).
            if is_replication_data_route(&route) && p.is_anonymous() {
                return finish(deny(Denied::Unauthenticated, unauth(req.headers()), &p));
            }
            let ds = ds_of(&route, req.uri()).unwrap_or_default();
            // the branch routes need the dataset visible on some branch; their handlers
            // check each branch a request names
            let branch_routes = route.starts_with("/$/branches/")
                || route.starts_with("/$/gate/")
                || route.starts_with("/$/vocabularies/")
                || route.starts_with("/api/v1/datasets/{ds}/merge-requests")
                || route.starts_with("/api/v1/datasets/{ds}/change-requests")
                || route.starts_with("/$/merge/")
                || route.starts_with("/$/revert/")
                || route.starts_with("/$/cherry-pick/")
                || route.starts_with("/$/commit-graph/")
                || route == "/$/forms/{ds}/check"
                || route == "/$/forms/{ds}/save";
            let have = if branch_routes {
                p.level_any_branch(&ds)
            } else {
                p.level(&ds)
            };
            // through the route's endpoint, for grants limited to some endpoints
            let e = if branch_routes {
                None
            } else if direct_read {
                Some(Endpoint::GspR)
            } else {
                endpoint(&route, &method, req.uri(), req.headers())
            };
            let through = match e {
                Some(e) => p.level_at(&ds, e),
                None => have,
            };
            if through.is_none_or(|h| h < lvl) {
                if p.is_anonymous() {
                    if let Some(view) = managed_view(&route, &method, req.uri().path())
                        && p.level_any_branch(&ds).is_some()
                        && st.declared(&ds)
                    {
                        crate::http::views::manage_refused(&ds, &view, &p, "level");
                    }
                    return finish(deny(Denied::Unauthenticated, unauth(req.headers()), &p));
                }
                // a branch the grants do not cover answers as one that does not exist;
                // everyone who sees the dataset knows its main exists
                let visible = st.declared(&ds) && p.level_any_branch(&ds).is_some();
                if have.is_none() && visible {
                    match branch.as_deref() {
                        Some(b) if b != sparkles::branch::MAIN => {
                            let body = serde_json::json!({
                                "error": format!("no such branch: {b}"),
                                "code": "no-such-branch",
                            });
                            let mut r =
                                (StatusCode::NOT_FOUND, axum::Json(body.clone())).into_response();
                            r.extensions_mut().insert(crate::http::ErrorJson(body));
                            return finish(deny(Denied::Hidden, r, &p));
                        }
                        _ => {
                            count(Denied::Forbidden);
                            if let Some(view) = managed_view(&route, &method, req.uri().path()) {
                                crate::http::views::manage_refused(&ds, &view, &p, "level");
                            }
                            let msg =
                                format!("{} access to branch main of /{ds} required", lvl.as_str());
                            return finish(forbidden(&p, &msg));
                        }
                    }
                }
                if have.is_none() || !st.declared(&ds) {
                    // the same body as the handlers' own 404
                    let msg = format!("no such dataset: /{ds}");
                    let r = json_error(StatusCode::NOT_FOUND, &msg);
                    return finish(deny(Denied::Hidden, r, &p));
                }
                count(Denied::Forbidden);
                // the caller sees the dataset, so the refusal of a view's management is
                // recorded as a decision on the view
                if let Some(view) = managed_view(&route, &method, req.uri().path()) {
                    crate::http::views::manage_refused(&ds, &view, &p, "level");
                }
                let msg = match e {
                    Some(e) => denial_message(&ds, lvl, e, have),
                    None => format!("{} access to /{ds} required", lvl.as_str()),
                };
                return finish(forbidden(&p, &msg));
            }
            // routes that report on, or change, every graph at once refuse a caller whose
            // grants cover only some graphs
            if let Some(e) = e
                && whole_dataset(&route, &method)
                && p.view(&ds, e).is_some()
            {
                count(Denied::Forbidden);
                let msg = format!(
                    "{} covers every graph of /{ds}, and your access is limited to some graphs or triples",
                    route.replace("{ds}", &ds)
                );
                return finish(forbidden(&p, &msg));
            }
        }
    }

    // pass
    let report = report_of(&p, None);
    let mut resp = authorized(st, p, req, next).await;
    if (route.starts_with("/$/")
        || route.starts_with("/api/v1/")
        || route == "/ld"
        || route.starts_with("/ld/"))
        && !resp.headers().contains_key(header::CACHE_CONTROL)
    {
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    // a handler's own denial (re-check, target check) keeps its report
    let denied = resp.extensions().get::<AuthReport>().and_then(|r| r.denied);
    match denied {
        Some(kind) => count(kind),
        None => {
            resp.extensions_mut().insert(report);
        }
    }
    finish(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        m
    }

    #[test]
    fn dataset_root_classification() {
        let n = |m: Method, uri: &str, ct: &str| {
            need(
                "/{ds}",
                &m,
                &uri.parse().unwrap(),
                &h(&[("content-type", ct)]),
            )
            .unwrap()
        };
        let r = Need::Dataset(Level::Read);
        let w = Need::Dataset(Level::Write);
        assert_eq!(n(Method::GET, "/ds?query=x", ""), r);
        assert_eq!(n(Method::GET, "/ds?update=x", ""), w);
        assert_eq!(n(Method::POST, "/ds", "application/sparql-update"), w);
        assert_eq!(n(Method::POST, "/ds", "application/sparql-query"), r);
        assert_eq!(n(Method::GET, "/ds", ""), r);
        assert_eq!(
            n(Method::POST, "/ds", "application/x-www-form-urlencoded"),
            r
        );
        assert_eq!(n(Method::POST, "/ds", "text/turtle"), w);
        assert_eq!(n(Method::PUT, "/ds", "text/turtle"), w);
        assert_eq!(n(Method::DELETE, "/ds", ""), w);
    }

    #[test]
    fn an_ontology_summary_that_fetches_imports_is_a_gated_write() {
        let n = |m: Method, uri: &str| {
            need("/$/ontology/{ds}", &m, &uri.parse().unwrap(), &h(&[])).unwrap()
        };
        let r = Need::Dataset(Level::Read);
        let a = Need::Dataset(Level::Admin);
        assert_eq!(n(Method::GET, "/$/ontology/ds"), r);
        assert_eq!(n(Method::GET, "/$/ontology/ds?imports=dataset"), r);
        assert_eq!(n(Method::GET, "/$/ontology/ds?imports=fetch"), a);
        assert_eq!(n(Method::HEAD, "/$/ontology/ds?imports=fetch"), a);
        // a repeated parameter cannot hide the fetch from the gates
        assert_eq!(
            n(Method::GET, "/$/ontology/ds?imports=dataset&imports=fetch"),
            a
        );
        assert!(origin_gated(&Method::GET, a));
        let fetching: Uri = "/$/ontology/ds?view=head&imports=fetch".parse().unwrap();
        assert!(writes_on_read("/$/ontology/{ds}", &fetching));
        for suffix in [
            "axioms",
            "entities",
            "entity",
            "hierarchy",
            "classification",
            "individuals",
            "term",
            "search",
        ] {
            let route = format!("/$/ontology/{{ds}}/{suffix}");
            assert!(writes_on_read(&route, &fetching));
            assert_eq!(need(&route, &Method::GET, &fetching, &h(&[])), Some(a));
        }
        assert!(!writes_on_read(
            "/$/ontology/{ds}",
            &"/$/ontology/ds?imports=true".parse().unwrap()
        ));
    }

    #[test]
    fn validation_routes_read_the_dataset() {
        for route in ["/{ds}/shacl", "/{ds}/shex"] {
            let n = need(route, &Method::POST, &"/ds/x".parse().unwrap(), &h(&[]));
            assert_eq!(n, Some(Need::Dataset(Level::Read)), "{route}");
        }
    }

    #[test]
    fn the_quality_record_is_read_by_readers_of_every_graph() {
        let n = |m: &Method, r: &str| need(r, m, &"/x".parse().unwrap(), &h(&[]));
        for (m, route, level) in [
            (Method::GET, "/$/validation/{ds}/timeline", Level::Read),
            (Method::GET, "/$/validation/{ds}/results", Level::Read),
            (Method::POST, "/$/validation/{ds}/results", Level::Read),
            (Method::POST, "/$/validation/{ds}/introduced", Level::Read),
            (Method::POST, "/$/validation/{ds}/backfill", Level::Admin),
        ] {
            assert_eq!(n(&m, route), Some(Need::Dataset(level)), "{m} {route}");
            assert!(whole_dataset(route, &m), "{m} {route}");
        }
    }

    #[test]
    fn a_quota_is_read_by_readers_and_set_by_server_admins() {
        let n = |m: Method| need("/$/quota/{ds}", &m, &"/x".parse().unwrap(), &h(&[]));
        assert_eq!(n(Method::GET), Some(Need::Dataset(Level::Read)));
        for m in [Method::PUT, Method::DELETE] {
            assert_eq!(n(m), Some(Need::Server(ServerPerm::ServerAdmin)));
        }
    }

    #[test]
    fn backup_route_needs() {
        let n = |m: Method, route: &str| need(route, &m, &"/x".parse().unwrap(), &h(&[]));
        let admin = Some(Need::Server(ServerPerm::ServerAdmin));
        assert_eq!(n(Method::GET, "/$/repositories"), Some(Need::Caller));
        assert_eq!(n(Method::POST, "/$/repositories"), admin);
        for route in [
            "/$/repositories/{repo}",
            "/$/repositories/{repo}/backups",
            "/$/repositories/{repo}/protected/{backup}",
            "/$/repositories/{repo}/locks",
            "/$/backup-policies",
            "/$/backup-policies/{policy}/runs",
        ] {
            assert_eq!(n(Method::GET, route), admin, "{route}");
        }
        for route in [
            "/$/repositories/{repo}/protected/{backup}/check",
            "/$/repositories/{repo}/protected/{backup}/restore",
            "/$/repositories/{repo}/test",
            "/$/repositories/{repo}/verify",
            "/$/repositories/{repo}/gc",
            "/$/backup-policies/preview",
            "/$/backup-policies/{policy}/run",
            "/$/backup-policies/{policy}/retention",
        ] {
            assert_eq!(n(Method::POST, route), admin, "{route}");
        }
        assert_eq!(
            n(Method::DELETE, "/$/repositories/{repo}/locks/{id}"),
            admin
        );
        let read = Some(Need::Dataset(Level::Read));
        let adm = Some(Need::Dataset(Level::Admin));
        assert_eq!(n(Method::GET, "/api/v1/datasets/{ds}/backups"), read);
        assert_eq!(n(Method::POST, "/api/v1/datasets/{ds}/backups"), adm);
        assert_eq!(
            n(Method::GET, "/api/v1/datasets/{ds}/backups/{repo}/{backup}"),
            read
        );
        assert_eq!(
            n(
                Method::DELETE,
                "/api/v1/datasets/{ds}/backups/{repo}/{backup}"
            ),
            adm
        );
        assert_eq!(
            n(
                Method::POST,
                "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore"
            ),
            adm
        );
        assert_eq!(
            n(
                Method::POST,
                "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify"
            ),
            adm
        );
        // the dataset of a backup route is its first parameter
        let uri: Uri = "/api/v1/datasets/wiki/backups/local/b1/restore"
            .parse()
            .unwrap();
        assert_eq!(
            ds_of(
                "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore",
                &uri
            )
            .as_deref(),
            Some("wiki")
        );
        // cancelling is checked by the handler
        assert_eq!(n(Method::DELETE, "/$/tasks/{id}"), Some(Need::Caller));
        // formatting and linting read no dataset
        assert_eq!(n(Method::POST, "/$/format"), Some(Need::Caller));
        assert_eq!(n(Method::POST, "/$/lint"), Some(Need::Caller));
    }

    #[test]
    fn geo_route_needs() {
        let n = |m: Method, route: &str| need(route, &m, &"/x".parse().unwrap(), &h(&[]));
        let read = Some(Need::Dataset(Level::Read));
        let adm = Some(Need::Dataset(Level::Admin));
        assert_eq!(n(Method::GET, "/$/geo/{ds}"), read);
        assert_eq!(n(Method::PUT, "/$/geo/{ds}"), adm);
        assert_eq!(n(Method::DELETE, "/$/geo/{ds}"), adm);
        assert_eq!(n(Method::POST, "/$/geo/{ds}/rebuild"), adm);
        assert_eq!(n(Method::GET, "/{ds}/geo"), read);
        assert_eq!(n(Method::POST, "/$/geo/convert"), Some(Need::Caller));
        let uri: Uri = "/$/geo/places/rebuild".parse().unwrap();
        assert_eq!(
            ds_of("/$/geo/{ds}/rebuild", &uri).as_deref(),
            Some("places")
        );
    }

    #[test]
    fn origins() {
        let allowed = |o: &str| o == "https://yasgui.example";
        let x = |pairs: &[(&str, &str)]| cross_origin(&h(pairs), allowed, None);
        assert!(!x(&[("host", "a:3030")]));
        assert!(!x(&[("host", "a:3030"), ("origin", "http://a:3030")]));
        assert!(x(&[("host", "a:3030"), ("origin", "https://evil.example")]));
        assert!(!x(&[
            ("host", "a:3030"),
            ("origin", "https://yasgui.example")
        ]));
        assert!(x(&[
            ("host", "a"),
            ("origin", "http://a"),
            ("x-forwarded-proto", "https")
        ]));
        assert!(x(&[("host", "a:3030"), ("sec-fetch-site", "cross-site")]));
        // an allowed origin's pages are cross-site
        assert!(!x(&[
            ("host", "a:3030"),
            ("origin", "https://yasgui.example"),
            ("sec-fetch-site", "cross-site")
        ]));
        assert!(x(&[
            ("host", "a:3030"),
            ("origin", "http://a:3030"),
            ("sec-fetch-site", "cross-site")
        ]));
        assert!(!x(&[("host", "a:3030"), ("sec-fetch-site", "same-origin")]));
        // with a public URL, Host does not matter
        let pu = Some("https://sparql.example.org");
        assert!(!cross_origin(
            &h(&[("host", "evil"), ("origin", "https://sparql.example.org")]),
            allowed,
            pu
        ));
        assert!(cross_origin(
            &h(&[("host", "a:3030"), ("origin", "http://a:3030")]),
            allowed,
            pu
        ));
    }
}
