---
description: Fuseki's HTTP protocols and admin API, GraphQL, stored queries, the resource catalog, and access control over datasets, graphs and triples.
---

# Server and security

A client needs a dataset, an endpoint and permission to use it. Start with a
[query](#server-and-protocols), then check [what the caller can see](#access-control-and-security)
before giving an application write access. For a Fuseki deployment, check the
[configuration and data migration steps](../USAGE.md#migrating-from-fuseki) separately.

On a server with authentication enabled, a request for protected data passes through access checks before the engine reads or writes the graph.

```mermaid
flowchart TD
    clients["HTTP, Fuseki, GraphQL, and MCP"] --> auth["Authentication (OIDC, Bearer, mTLS, Basic)"]
    auth --> acl["Dataset, Graph, and Triple Access Control"]
    acl -->|"unauthorized"| refuse["Refuse (401, 403, or 404)"]
    acl -->|"granted"| guard["Disclosure Guard and PreparedView"]
    guard --> engine["Query and Write Engine"]
```

## Server and protocols

Start the [HTTP server](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui) with the `books`
dataset and check for a title from a second terminal.
This request uses the default loopback address with authentication off.

```sh
curl --fail --get http://127.0.0.1:3030/books/sparql \
  -H 'Accept: application/sparql-results+json' \
  --data-urlencode 'query=ASK { ?book <https://example.org/title> ?title }'
```

With the quickstart data the JSON response contains `"boolean": true`.
A successful `false` can also mean the titles are in another
graph or outside the caller's grants. Check [graph access](#graph-and-triple-protections)
before treating an empty result as missing data.

### SPARQL protocol and Fuseki compatibility

| Operation | Route for `books` | Client behaviour |
|---|---|---|
| Query or update RDF | `/books/sparql`, `/books/update` | Jena's [HTTP clients](../USAGE.md#fuseki-and-jena-clients) use these endpoints. Updates need write permission. |
| Read or replace one graph | `/books/data?default` or `/books/data?graph=IRI` | Use Graph Store GET or PUT. Direct naming by request URL requires `--gsp-direct-naming`. |
| Add a file or apply a change | `/books/upload`, `/books/patch` | Upload RDF or send an [RDF Patch](../API.md#applying-rdf-patch) in text or binary form. |
| [Apply a reviewed change](../API.md#reviewed-updates-and-uploads) | `/books/update`, `/books/upload` | The server checks the branch and head under the writer lock before publishing. |
| Discover supported operations | `GET /books/sparql` without a query | The [Service Description](../API.md#service-description) reflects the caller's grants. |
| Manage datasets | `/$/datasets` | Check [accepted assemblers](../API.md#datasets-admin) before reusing a Fuseki creation request. |

For the full [OpenAPI description](../API.md#openapi-description), request
`/$/openapi.json` or `/$/openapi.yaml`, or run `sparkles openapi` offline.
Use `sparkles config check fuseki PATH` to inspect which configuration entries convert,
need manual changes or have no equivalent. Review approximations before using
`serve --fuseki-config`.

### GraphQL

Install a schema at `/$/graphql/{ds}` or with [`sparkles graphql`](../USAGE.md#graphql).
Start from SHACL or data shapes, then map the SDL with `@rdf`, `@prefix`,
`@lang` and `@single`. The [read-only endpoint](../API.md#graphql) at
`/{ds}/graphql` runs each request at one commit under the caller's graph and
triple grants. It checks depth and node budgets before execution and supports
introspection, boolean filters and cursor pagination.

### Stored queries

Manage versioned definitions at `/$/queries/{ds}` and run them at
`/{ds}/queries/{name}`. Use `If-Match` when editing a definition. Parameters
bind RDF terms directly, and the caller's endpoint grants and budgets still
apply. Definitions in `queries.json` survive backups and clones and can appear
as MCP tools. See [CLI examples](../USAGE.md#stored-queries) and
[HTTP parameters and errors](../API.md#stored-queries).

### Resource catalog

Server administrators register sources, vocabularies and datasets at
[`/$/resources`](../API.md#resource-catalog). Registered vocabularies have unique
namespaces and prefixes. Registered versions are immutable. Export them as JSON
or DCAT 3, PROV-O and SPDX RDF. With `--license-policy enforce`, restricted or
unknown licences block export. Check the resulting `NOTICE` obligations.

Use **Datasets → Sources**, `sparkles source` or the `catalog_*` MCP tools to
[stage and verify a source](../API.md#source-manager) under the outbound policy.
Loading replaces the selected graphs. The [catalog example](../examples/resource-catalog/README.md)
uses a disposable dataset and checks all three vocabulary graphs after loading.

### Linked-data publishing

[Publish a hosted namespace](../USAGE.md#publishing-linked-data) to serve the
server's own catalog resources and datasets under caller grants. The `/$/ld`
routes negotiate HTML, Turtle, JSON-LD, RDF/XML and N-Triples. Slash IRIs use
`303` redirects and hash IRIs use `200`. Pinned `versionIri` snapshots carry
Memento headers.

The [publishing reference](../API.md#linked-data-publishing) covers redirects
for Apache, w3id and PURL, offline HTML ontology documentation, faceted search
and the OLS4 subset at `/ols4/api`. Public-hub mode remains outside this scope.

## Access control and security

By default Sparkles listens on loopback and gives local requests full permissions.
Enable `serve --auth-config FILE` before [exposing the server](../USAGE.md#network-exposure).
With authentication enabled, anonymous callers have only the grants in
`[anonymous]`, which default to none. Invalid credentials return `401`.

### Authentication, sessions, and transport

Choose an [identity source](../API.md#principals-and-credentials) such as Basic,
a scoped token, OIDC, Cloudflare Access or a trusted proxy. Use
[TLS](../USAGE.md#tls) for credentials in transit. The server reloads the
certificate and key when they change. A policy change during authentication
can return `503 authority-changed`. Revoking a credential ends its streams.

For an existing dataset with authentication enabled, check the caller's
[effective permissions](../API.md#permissions) before changing its grants.

| Caller | Request | Outcome |
|---|---|---|
| Anonymous, no grant | Query `/books/sparql` | `401` challenges the caller to authenticate. |
| Signed in, no access to `books` | Query the same URL | `404` hides the dataset, just as if the name were unknown. |
| Signed in, read only | Query, then submit an update | A permitted query returns visible matches. The update returns `403`. |
| Writer with access to the target graph and update endpoint | Insert a permitted triple | The update can commit if validation and server policy allow it. Changing validation settings requires dataset administration. |
| Dataset administrator only | Create a new dataset | `403` denies creation. The operation requires `server-admin`. |

Grants from users and roles combine. Token scope further limits the owner's
rights. Check `metrics` separately for monitoring and `federate` for remote
`SERVICE` and HTTP `LOAD`. The [outbound policy](../USAGE.md#outbound-requests-service-and-load)
still applies. A read-only server refuses writes even for administrators.

For [MCP over HTTP](../USAGE.md#over-http), `--mcp` enables the transport.
The tool profile controls which tools appear. A SPARQL write also requires
`--mcp-allow-update` and permission to update the target dataset and graphs.
[OAuth discovery](../API.md#oauth-for-the-mcp-endpoint) and
[agent memory grants](../USAGE.md#agent-memory-grants) cover separate decisions.

### Graph and triple protections

For a catalog reader, add this grant to the relevant `[[users]]` entry.
Assume the user has no broader grants through roles or other entries.

```toml
[[users.grants]]
dataset = "books"
level = "read"
graphs = ["urn:catalog:public"]
endpoints = ["query", "gsp-r"]
```

The title query above now sees an empty default graph under the default server
settings. To search the granted graph, name it in the query.

```sparql
ASK { GRAPH <urn:catalog:public> { ?book <https://example.org/title> ?title } }
```

| Caller | Request | Outcome |
|---|---|---|
| Catalog reader | Query `GRAPH <urn:catalog:private>` or retrieve that graph with Graph Store GET | The query finds no matches. GET returns `404`. |
| Reader with access to the dataset through other endpoints | Use an endpoint outside the grants | `403` leaves the dataset visible. |
| Graph- or triple-restricted reader, even with the validation endpoint | Validate with `/{ds}/shacl` or `/{ds}/shex` | `403` prevents a report from revealing data outside the visible graphs and triples. |
| Restricted writer | Insert into a graph outside the write grant | `403` rejects the entire write. A validation rejection instead returns `422` without the detailed report. |
| Catalog reader with `view:title-count` added to `endpoints` | Read the published `title-count` view through `query` | The reader gets the view result even if the inputs include private graphs. Those graphs stay hidden. |

[Graph grants](../API.md#graph-level-access-control) can also name the default
graph explicitly. A wildcard alone does not include it. [Triple protections](../API.md#protections-of-triples)
can hide facts by predicate, subject class, graph or caller-bound pattern.
A visible triple can still mention an IRI from a hidden fact.

A named [view grant](../API.md#incremental-views) opens no endpoint by itself.
Without it the server must establish full access or coverage of the view
principal's grants. A failed check returns `403 view-access`. The audit log
records refused and explicitly granted reads.

### Read-view preparation limits

Embedded Rust callers can bound the memory and time spent preparing a filtered
read and cancel it through `GraphAccess::masked_controlled` and `Preparation`.
The prepared view retains its memory reservation while in use. See
[engine-enforced access control](../ARCHITECTURE.md#engine-enforced-access-control)
for the lifetime rules and [bounded preparation](../specs/C29-bounded-view-preparation/README.md)
for coverage. Guarded `Dataset` queries and reads for [SHACL editing forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
do not share this preparation budget.

## Configuration and usage

- [Server flags](../USAGE.md#serve-options) cover network access, timeouts, CPU placement and caches.
- [Runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime) configure the process.
- [Route permissions](../API.md#route-permissions) list the level each request needs.
- [Operations](../operations/README.md#observability) covers request IDs, audit logs and metrics.

## Known gaps

### Server, access control and operations

| Area | Current limitation |
|---|---|
| Fuseki and ARQ parity | Assemblers cover single datasets. Direct Graph Store naming is a startup option. JVM metrics and [some ARQ constructs](../COMPARISON.md) are unavailable. |
| Access control | Change feeds refuse callers with data-dependent triple protections. Visible triples can still reference the same IRIs as hidden triples. |
| GraphQL and stored queries | GraphQL lacks mutations, subscriptions, persisted queries and a UI page. The CLI manages local definitions. Python and JVM lack stored updates and JVM lacks list parameters. |
| Catalog and Git sync | The catalog requires administrator access and lacks mirrors, Croissant export and resumable downloads. Search and OLS4 discovery do not enforce redistribution licences. See [Git sync limits](../storage/versioning.md#known-gaps). |
| Scheduling and replication | P-core placement targets Linux on hybrid Intel CPUs. [Read replicas](../operations/README.md#replication) follow a single dataset's `main` branch asynchronously. |
| Backup encryption | Backups cover individual datasets. Live RDF files remain unencrypted. Repository keys lack KMS, Vault and age recipient support. |

Check queries using `js:`, `afn:context`, `lfn:`, the `JSON` query form,
`EXISTS` group elements or multi-argument `AGG` before migrating. The server
does not implement those ARQ extensions.

## Roadmap

The [roadmap](../ROADMAP-DETAILS.md#completion-paths-for-partially-complete-specs) tracks
remaining protocol and access-control work. The [capability matrix](../CAPABILITIES.md#capability-status)
summarizes what each interface supports.
