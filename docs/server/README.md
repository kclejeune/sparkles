---
description: Fuseki's HTTP protocols and admin API, GraphQL, stored queries, the resource catalog, and access control over datasets, graphs and triples.
---

# Server and security

Sparkles serves SPARQL, Fuseki admin routes, GraphQL, stored queries, linked data, and MCP behind dataset-, graph-, and triple-level access control. See [migrating from Fuseki](../USAGE.md#migrating-from-fuseki) for configuration and data conversion.

```mermaid
flowchart TD
    clients["HTTP, Fuseki, GraphQL, and MCP"] --> auth["Authentication (OIDC, Bearer, mTLS, Basic)"]
    auth --> acl["Dataset, Graph, and Triple Access Control"]
    acl -->|"unauthorized"| refuse["Refuse (401, 403, or 404)"]
    acl -->|"granted"| guard["Disclosure Guard and PreparedView"]
    guard --> engine["Query and Write Engine"]
```

## Server and protocols

Sparkles exposes Fuseki-compatible HTTP endpoints, GraphQL, versioned stored queries, a resource catalog, and linked-data publishing from one binary.

Start the [HTTP server](../../README.md#http-query) with the `books` dataset on the default loopback address with authentication off, then query for a title from a second terminal:

```sh
curl --fail --get http://127.0.0.1:3030/books/sparql \
  -H 'Accept: application/sparql-results+json' \
  --data-urlencode 'query=ASK { ?book <https://example.org/title> ?title }'
```

The quickstart returns `"boolean": true`. A `false` response can also indicate hidden graphs or missing grants; verify [graph access](#graph-and-triple-protections).

### SPARQL protocol and Fuseki compatibility

| Operation | Route (`books`) | Behaviour |
|---|---|---|
| Query / update | `/books/sparql`, `/books/update` | Jena [HTTP clients](../USAGE.md#fuseki-and-jena-clients); updates require write grants |
| Graph Store | `/books/data?default`, `?graph=IRI` | GET/PUT; direct URL naming requires `--gsp-direct-naming` |
| Upload / patch | `/books/upload`, `/books/patch` | RDF uploads and text/binary [RDF Patch](../API.md#applying-rdf-patch) |
| [Reviewed write](../API.md#reviewed-updates-and-uploads) | `/books/update`, `/books/upload` | Verifies branch and head under writer lock |
| Service Description | `GET /books/sparql` (no query) | Filtered by caller grants ([API.md](../API.md#service-description)) |
| Dataset admin | `/$/datasets` | Supports [accepted assemblers](../API.md#datasets-admin) |

Fetch the [OpenAPI spec](../API.md#openapi-description) at `/$/openapi.json`, `/$/openapi.yaml`, or `sparkles openapi`. Inspect Fuseki config translation with `sparkles config check fuseki PATH` before running `serve --fuseki-config`.

### GraphQL

Install an SDL schema with `@rdf`, `@prefix`, `@lang`, and `@single` at `/$/graphql/{ds}` or via [`sparkles graphql`](../USAGE.md#graphql). The read-only endpoint `/{ds}/graphql` runs at one commit under caller grants, enforcing depth/node budgets with introspection, boolean filters, and cursor pagination ([API.md](../API.md#graphql)).

### Stored queries

Manage versioned definitions at `/$/queries/{ds}` (`If-Match` on edits) and invoke them at `/{ds}/queries/{name}`. Parameters bind RDF terms directly under caller grants and budgets; `queries.json` survives backups/clones and exposes definitions as MCP tools ([USAGE.md](../USAGE.md#stored-queries), [API.md](../API.md#stored-queries)).

### Resource catalog

Administrators register sources, unique-namespace vocabularies, immutable versions, and datasets at [`/$/resources`](../API.md#resource-catalog), exporting JSON or DCAT 3/PROV-O/SPDX RDF (`--license-policy enforce` blocks restricted/unknown licences). Stage and verify sources via **Datasets → Sources**, `sparkles source`, or `catalog_*` MCP tools ([API.md](../API.md#source-manager), [example](../examples/resource-catalog/README.md)); loading replaces selected graphs.

### Linked-data publishing

[Hosted namespaces](../USAGE.md#publishing-linked-data) serve catalog resources and datasets at `/$/ld` under caller grants, negotiating HTML, Turtle, JSON-LD, RDF/XML, and N-Triples (`303` for slash IRIs, `200` for hash IRIs, Memento headers for pinned `versionIri`). [API.md](../API.md#linked-data-publishing) covers Apache/w3id/PURL redirects, offline HTML docs, faceted search, and the `/ols4/api` subset.

## Access control and security

Sparkles binds loopback with full local permissions by default. Enable `serve --auth-config FILE` before [network exposure](../USAGE.md#network-exposure); anonymous callers then get `[anonymous]` grants only (default none), and invalid credentials return `401`.

### Authentication, sessions, and transport

Supports Basic, scoped tokens, OIDC, Cloudflare Access, and trusted proxies ([API.md](../API.md#principals-and-credentials)) over hot-reloading [TLS](../USAGE.md#tls). Policy changes during auth can return `503 authority-changed`; revoking a credential closes its streams. Check [effective permissions](../API.md#permissions) before editing grants.

| Caller | Request | Outcome |
|---|---|---|
| Anonymous, no grant | Query `/books/sparql` | `401` challenge |
| Signed in, no `books` grant | Query `/books/sparql` | `404` hides dataset |
| Read-only caller | Query / update | Visible matches / `403` |
| Writer with graph + update grant | Insert permitted triple | Commits if guard/policy pass (changing guards needs dataset admin) |
| Dataset admin only | Create dataset | `403` (requires `server-admin`) |

User and role grants combine by union, so adding a narrower grant cannot restrict existing access, while token scopes narrow an owner's rights. `metrics` and `federate` (`SERVICE` and HTTP `LOAD`, still bound by the [outbound policy](../USAGE.md#outbound-requests-service-and-load)) grant separately, and read-only servers reject all writes even for administrators. HTTP MCP (`--mcp`) filters tools by profile and requires `--mcp-allow-update` plus write grants for updates ([USAGE.md](../USAGE.md#over-http), [OAuth](../API.md#oauth-for-the-mcp-endpoint), [memory grants](../USAGE.md#agent-memory-grants)).

### Graph and triple protections

For a catalog reader, add the following grant to the relevant `[[users]]` entry, assuming the reader has no broader grants through roles or other entries (grants combine by union, so a narrower grant does not override wider access):

```toml
[[users.grants]]
dataset = "books"
level = "read"
graphs = ["urn:catalog:public"]
endpoints = ["query", "gsp-r"]
```

Default-graph queries now see an empty graph; query the granted graph explicitly:

```sparql
ASK { GRAPH <urn:catalog:public> { ?book <https://example.org/title> ?title } }
```

| Caller | Request | Outcome |
|---|---|---|
| Catalog reader | Query/GET `urn:catalog:private` | Empty matches / `404` |
| Reader on other endpoints | Call ungranted endpoint | `403` |
| Graph/triple-restricted reader | `/{ds}/shacl` or `/{ds}/shex` | `403` (prevents data leaks) |
| Restricted writer | Write outside grant / fail guard | `403` / `422` (no detail report) |
| Reader with `view:title-count` | Read view via `query` | Returns view; private inputs stay hidden |

[Graph grants](../API.md#graph-level-access-control) name the default graph explicitly (wildcards exclude it). [Triple protections](../API.md#protections-of-triples) filter by predicate, subject class, graph, or caller-bound pattern, though visible triples can still mention IRIs from hidden facts. Named [view grants](../API.md#incremental-views) open no endpoint alone; without one, reads need full coverage or matching view-principal grants (`403 view-access`, audited).

### Read-view preparation limits

Embedded Rust callers bound memory, time, and cancellation for filtered reads via `GraphAccess::masked_controlled` and `Preparation`, retaining the reservation while active ([access control](../ARCHITECTURE.md#engine-enforced-access-control), [bounded preparation](../specs/C29-bounded-view-preparation/README.md)). Guarded `Dataset` queries and [SHACL forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives) do not share this budget.

## Configuration and usage

Sparkles documents server setup across [server flags](../USAGE.md#serve-options), [runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime), [route permissions](../API.md#route-permissions), and [observability](../operations/README.md#observability).

## Known gaps

### Server, access control and operations

- Fuseki assemblers cover single datasets, direct Graph Store naming is startup-only, and Sparkles omits JVM metrics as well as `js:`, `afn:context`, `lfn:`, `JSON` queries, `EXISTS` group elements, and multi-argument `AGG` ([COMPARISON.md](../COMPARISON.md)).
- Change feeds refuse data-dependent triple protections, and visible triples can still reference hidden IRIs.
- GraphQL lacks mutations, subscriptions, persisted queries, and a UI page. The CLI manages local stored queries only, Python and JVM lack stored updates, and the JVM binding lacks list parameters.
- The resource catalog requires admin access and lacks mirrors, Croissant export, and resumable downloads, while search and OLS4 skip licence enforcement ([Git sync limits](../storage/versioning.md#known-gaps)).
- P-core placement targets Linux hybrid Intel CPUs, and [replicas](../operations/README.md#replication) follow one dataset's `main` branch asynchronously. Backups cover single datasets, live RDF files stay unencrypted, and repository keys lack KMS, Vault, and age support.

## Roadmap

The [roadmap](../ROADMAP-DETAILS.md#completion-paths-for-partially-complete-specs) tracks remaining protocol and security work; see the [capability matrix](../CAPABILITIES.md#capability-status) for current coverage.
