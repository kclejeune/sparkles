---
description: Fuseki's HTTP protocols and admin API, GraphQL, stored queries, the resource catalog, and access control over datasets, graphs and triples.
---

# Server and security

Sparkles serves Apache Jena Fuseki's HTTP protocols and administration API alongside read-only GraphQL, versioned stored queries, a DCAT 3 resource catalog, linked-data publishing, and layered access control over datasets, graphs, and triples. The [capability matrix](../CAPABILITIES.md#capability-status) records delivery status.

```mermaid
flowchart TD
    clients["HTTP, Fuseki, GraphQL, and MCP"] --> auth["Authentication (OIDC, Bearer, mTLS, Basic)"]
    auth --> acl["Dataset, Graph, and Triple Access Control"]
    acl -->|"unauthorized"| refuse["Refuse (401, 403, or 404)"]
    acl -->|"granted"| guard["Disclosure Guard and PreparedView"]
    guard --> engine["Query and Write Engine"]
```

## Server and protocols

The server implements Fuseki's SPARQL, Graph Store, and `/$/` administration protocols while adding GraphQL, stored queries, a resource catalog, linked-data publishing, and OpenAPI 3.1. The [MCP server for agents](../ai/README.md#mcp-server) lives in the AI guide.

### SPARQL protocol and Fuseki compatibility

Sparkles targets wire compatibility with Apache Jena and Fuseki clients (`mise run test:jena-clients` exercises `RDFConnectionRemote`, `RDFConnectionFuseki`, `GSP`, `DSP`, `QueryExecHTTP`, `UpdateExecHTTP`, and RDF Patch).

| Surface | Behaviour | Reference |
|---|---|---|
| Standard and admin protocols | Serves SPARQL 1.1/1.2 Protocol, Graph Store Protocol (including `urn:x-arq:DefaultGraph`, `UnionGraph`, and `--gsp-direct-naming`), uploads, Jena binary formats, and Fuseki's `/$/` admin routes. | [API.md](../API.md#datasets-admin) |
| Reviewed writes | The Apply representation and conditional uploads check the selected branch and head under the writer lock and retain the branch name through publication. | [API.md](../API.md#reviewed-updates-and-uploads) |
| Service Description and OpenAPI | `GET /{ds}/sparql` without a query returns a grant-filtered SPARQL 1.1 Service Description; `/$/openapi.json`, `/$/openapi.yaml`, and `sparkles openapi` publish OpenAPI 3.1. | [API.md](../API.md#service-description), [OpenAPI](../API.md#openapi-description) |
| Fuseki config migration | `sparkles config import fuseki` and `serve --fuseki-config` translate supported `config.ttl`, assembler, and `shiro.ini` configurations, classifying each item as converted, approximated, manual, or unsupported. | [G08](../specs/G08-fuseki-configuration.md) |
| Caching, timeouts, and CPUs | Supports query result caching (`--result-cache-mb`), stream idle and transfer timeouts, and Linux Intel P-core thread pinning. | [USAGE.md](../USAGE.md#threads-on-hybrid-processors), [ENVIRONMENT.md](../ENVIRONMENT.md#server-cli-and-http-runtime) |

### GraphQL

Each dataset can expose a read-only GraphQL endpoint at `/{ds}/graphql`, managed via `/$/graphql/{ds}` and `sparkles graphql` ([API.md](../API.md#graphql)). Administrators install SDL schemas with `@rdf`, `@prefix`, `@lang`, and `@single` directives (or draft them from SHACL/data shapes). Queries execute as batched queries pinned to one snapshot commit with cursor connections, boolean filters, pre-execution depth/node budgets, GraphQL introspection, and caller graph/triple grants.

### Stored queries

Named, parameterized SPARQL queries live per dataset in `queries.json`, survive backups and clones, and are managed via `/$/queries/{ds}`, `/{ds}/queries/{name}`, `sparkles queries`, and `sparkles::stored` ([API.md](../API.md#stored-queries)). Parameters bind as typed RDF terms through initial bindings, share endpoint grants and budgets, keep `If-Match` version history, and register automatically as MCP tools.

### Resource catalog

Server administrators manage provenance and metadata for external sources, vocabularies, and datasets in `resources.json` at `/$/resources` ([API.md](../API.md#resource-catalog), [C30](../specs/C30-resource-catalog/README.md)).

| Capability | Behaviour |
|---|---|
| Immutable versions and licences | Registered versions are immutable and export as JSON or DCAT 3/PROV-O/SPDX RDF. SPDX expressions propagate `NOTICE` obligations and refuse restricted or unknown exports under `--license-policy enforce`. |
| Namespaces and source manager | Vocabularies own unique server-wide namespaces and prefixes. **Datasets → Sources**, `/$/resources`, `sparkles source`, and `catalog_*` MCP tools stage checksummed URLs under the outbound policy, verify digests before replacing graphs, and record reloadable manifests ([API.md](../API.md#source-manager)). |

### Linked-data publishing

A server publishes its own catalog resources and datasets under caller grants across hosted namespaces and pinned version IRIs ([API.md](../API.md#linked-data-publishing), [C32](../specs/C32-linked-data-publishing/README.md); public-hub mode remains deferred). `/$/ld` routes negotiate HTML, Turtle, JSON-LD, RDF/XML, and N-Triples (`303` for slash IRIs, `200` for hash IRIs), resolve `versionIri` snapshots with Memento headers, export `.htaccess`/w3id/PURL recipes, generate offline-exportable HTML ontology docs under a script-free CSP, and serve faceted catalog search plus an OLS4 REST subset at `/ols4/api`.

## Access control and security

Authentication is disabled by default. When enabled via `serve --auth-config`, access is denied unless explicitly granted ([API.md](../API.md#authentication-and-access-control), [C09](../specs/C09-dataset-access-control.md)). Every authenticated request resolves its caller, checks dataset and endpoint grants, and runs through one filtered view across queries, search, and writes.

### Authentication, sessions, and transport

Grants assign `read`, `write`, or `admin` per dataset pattern plus server-wide `metrics`, `federate`, and `server-admin` permissions; hidden datasets return `404`.

| Mechanism | Details |
|---|---|
| Identity providers | HTTP Basic (argon2id), scoped revocable API tokens, OIDC (Authorization Code + PKCE, back-channel logout), JWKS JWTs with key rotation, Cloudflare Access, trusted forward-auth proxies, and `sparkles auth login`. |
| Reloads, revocation, and OAuth | Requests overlapping policy reloads return `503` (`authority-changed`); logout or revocation ends only that credential's streams. With OIDC and `--mcp`, `/$/mcp` publishes RFC 9728 metadata and `insufficient_scope` challenges ([API.md](../API.md#oauth-for-the-mcp-endpoint)). |
| TLS, limits, and audit | `--tls-cert`/`--tls-key` enables rustls HTTPS/HTTP2 with live cert reload. GCRA rate limits, `preauth` throttling, CSRF/CORS cookies, one [outbound network policy](../USAGE.md#outbound-requests-service-and-load), and `sparkles::audit` logging protect the server ([observability](../operations/README.md#observability)). |

### Graph and triple protections

Access control applies uniformly across queries, search, schema reports, diffs, change feeds, Graph Store, stored queries, MCP tools, and RDFS on read, while unrestricted callers keep standard plans and caches.

* **Graph and endpoint grants:** Restrict callers to named graphs or endpoints ([API.md](../API.md#graph-level-access-control)); hidden graphs appear absent and unpermitted writes fail before commit.
* **View grants:** Naming `view:{name}` in `endpoints` declassifies that incremental view without exposing underlying graphs; other callers need grant containment, and reads/refusals are audited ([API.md](../API.md#incremental-views)).
* **Triple protections:** Hide triples by predicate, subject class, graph, or caller-bound SPARQL pattern, lifted selectively by grant ([API.md](../API.md#protections-of-triples)); writes of protected triples are refused.

### Read-view preparation limits

Rust callers prepare permission masks under explicit memory, deadline, and cancellation budgets via `GraphAccess::masked_controlled` and `Preparation` ([C29](../specs/C29-bounded-view-preparation/README.md), [ARCHITECTURE.md](../ARCHITECTURE.md#engine-enforced-access-control)). `PreparedView` and `BoundEvidenceView` own their retained reservations and expose non-escaping read sources rather than raw snapshots, while guard providers implement `GuardDecision::exempt_controlled` over scoped handles. Evidence resolution and exact C25 references use controlled preparation; guarded `Dataset` queries and U02 readers remain under roadmap [item 395](../ROADMAP-DETAILS.md#tier-1-now).

## Configuration and usage

Server flags, hybrid CPU placement, and outbound policies live in [USAGE.md](../USAGE.md#outbound-requests-service-and-load) and [ENVIRONMENT.md](../ENVIRONMENT.md#server-cli-and-http-runtime). HTTP schemas for protocols, GraphQL, stored queries, catalog, authentication, OAuth, and protections live in [API.md](../API.md#authentication-and-access-control).

## Known gaps

### Server, access control and operations

| Area | Current limitation | Roadmap |
|---|---|---|
| Fuseki and ARQ parity | Omits JVM metrics, restricts assemblers to single datasets, sets direct GSP naming at startup only, and omits `js:`, `afn:context`, `lfn:`, `JSON` query form, `EXISTS` group elements, and multi-arg `AGG`. | [Items 69, 76](../ROADMAP-DETAILS.md#contents) |
| Access control | Change feeds refuse callers with data-dependent triple protections; protections hide triples rather than IRIs referenced inside visible triples. | [Item 75](../ROADMAP-DETAILS.md#tier-5-backlog) |
| GraphQL and stored queries | GraphQL omits mutations, subscriptions, persisted queries, and a UI page; `sparkles queries` is local-only, and Python/JVM omit stored updates (JVM also omits list parameters). | [Items 37, 1355](../ROADMAP-DETAILS.md#features) |
| Catalog, licences, and Git sync | Content-addressed mirrors, Croissant export, non-admin catalog access, licence-gated search/OLS4, download resume, and Git sync route/storage-root/memory/webhook limits remain open. | [Items 458, 526, 1138, 1139, 1390, 1391, 1470, 1471, 1600–1604](../ROADMAP-DETAILS.md#tier-3-big-bets) |
| Scheduling, replication, and backups | P-core pinning targets Linux Intel kernels only. Replication covers single-dataset async `main` replicas ([operations](../operations/README.md#replication)); live RDF disk files stay unencrypted, and backups are per-dataset without KMS/Vault or age-recipient repos. | [Items 61, 65, 66, 576](../ROADMAP-DETAILS.md#contents) |

## Roadmap

Core design specs are [C09](../specs/C09-dataset-access-control.md), [C12](../specs/C12-graph-access-control.md), [C12b](../specs/C12b-triple-access-control.md), [C29](../specs/C29-bounded-view-preparation/README.md), [C30](../specs/C30-resource-catalog/README.md), [C32](../specs/C32-linked-data-publishing/README.md), [G08](../specs/G08-fuseki-configuration.md), and [X03](../specs/X03-openapi-and-completions.md), prioritized in the [central roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs).
