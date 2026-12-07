---
description: Fuseki's HTTP protocols and admin API, GraphQL, stored queries, the resource catalog, and access control over datasets, graphs and triples.
---

# Server and security

Sparkles serves Apache Jena Fuseki's HTTP protocols and administration API alongside read-only GraphQL, versioned stored queries, a DCAT 3 resource catalog, and layered access control over datasets, graphs, and triples. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

```mermaid
flowchart LR
    clients["HTTP, Fuseki, GraphQL, and MCP"] --> auth["Authentication (OIDC, Bearer, mTLS, Basic)"]
    auth --> acl["Dataset, Graph, and Triple Access Control"]
    acl -->|"unauthorized"| refuse["Refuse (401, 403, or 404)"]
    acl -->|"granted"| guard["Disclosure Guard and PreparedView"]
    guard --> engine["Query and Write Engine"]
```

| Section | Topics |
|---|---|
| [Server and protocols](#server-and-protocols) | SPARQL, Graph Store, Fuseki admin routes, OpenAPI, GraphQL, stored queries, catalog, and linked data. |
| [Access control and security](#access-control-and-security) | Authentication methods, OAuth for MCP, TLS, graph and triple protections, rate limits, and view preparation. |
| [Configuration and usage](#configuration-and-usage) | Direct links to protocol, auth, GraphQL, stored query, and catalog guides. |
| [Known gaps](#known-gaps) | Missing ARQ/Fuseki items, GraphQL and catalog limits, and replication or encryption boundaries. |

## Server and protocols

The server implements Fuseki's SPARQL, Graph Store, and `/$/` administration protocols while adding GraphQL, stored queries, a resource catalog, linked-data publishing, and an OpenAPI 3.1 schema. The [MCP server for agents](../ai/README.md#mcp-server) is documented in the AI and agents guide.

### SPARQL protocol and Fuseki compatibility

Sparkles targets wire compatibility with Apache Jena and Fuseki clients while enforcing explicit streaming timeouts and hybrid-CPU scheduling. `mise run test:jena-clients` exercises Apache Jena's `RDFConnectionRemote`, `RDFConnectionFuseki`, `GSP`, `DSP`, `QueryExecHTTP`, `UpdateExecHTTP`, and RDF Patch writers against the server.

| Surface | Behaviour | Reference |
|---|---|---|
| Standard protocols and admin routes | Implements SPARQL 1.1/1.2 Protocol, Graph Store Protocol, file uploads, Jena's `urn:x-arq:DefaultGraph` and `urn:x-arq:UnionGraph` special graphs, and Fuseki's `/$/` admin API with matching JSON shapes. | [API.md](../API.md#service-description) |
| Service Description | Answering `GET` without a query on `/{ds}/sparql` or `/{ds}/query` returns a SPARQL 1.1 Service Description filtered by caller grants, including VoID links, extensions, and entailment regimes. | [API.md](../API.md#service-description) |
| Protocol options and formats | Accepts `using-graph-uri`, `?graph=union`, `?target=` on `/shacl`, `--gsp-direct-naming`, `output=`, `results=`, `force-accept`, and Jena's RDF Thrift, RDF Protobuf, RDF/JSON, TriX, and SPARQL Results Thrift formats. | [USAGE.md](../USAGE.md) |
| Fuseki configuration migration | `sparkles config import fuseki` converts `config.ttl`, `run/configuration/` services, and `shiro.ini` or `fuseki:passwd` into a `serve` script, migration script, argon2id auth config, and dataset settings. | [G08](../specs/G08-fuseki-configuration.md) |
| OpenAPI and result caching | Publishes OpenAPI 3.1 descriptions at `/$/openapi.json`, `/$/openapi.yaml`, and `sparkles openapi`. Controls query caching via `--result-cache-mb`, `nocache=true`, `/$/stats`, and `POST /$/cache/clear/{ds}`. | [X03](../specs/X03-openapi-and-completions.md), [API.md](../API.md#openapi-description) |
| Stream timeouts | Enforces a 60-second idle limit (`--stream-idle-timeout`) on unread ready output and an optional transfer ceiling (`--stream-transfer-timeout`) for streamed responses, cancelling execution cleanly on expiry. | [USAGE.md](../USAGE.md) |
| Hybrid-CPU scheduling | Pins request work to performance cores while capacity permits on Linux hosts with Intel hybrid processors. | [USAGE.md](../USAGE.md#threads-on-hybrid-processors) |

Admin routes cover `/$/datasets` (including assembler payloads and `?state=offline|active`), `/$/backups`, `/$/backups-list`, `/$/stats` with request counters, `/$/compact` with `deleteOld`, `/$/tasks`, `/$/server`, `/$/ping`, `/$/metrics`, and `/$/validate/*`. Running `serve --fuseki-config` translates supported Fuseki assemblers on startup and loads `ja:data` into memory as Fuseki does, reporting each item as converted, approximated, manual, ignored, or unsupported.

### GraphQL

Each dataset can expose a read-only GraphQL endpoint at `/{ds}/graphql`, backed by `sparkles-graphql` and managed through `/$/graphql/{ds}` and `sparkles graphql` ([API.md](../API.md#graphql)).

| Aspect | Behaviour |
|---|---|
| SDL mappings and drafts | Administrators install a GraphQL SDL schema with `@rdf`, `@prefix`, `@lang`, and `@single` directives. Initial drafts generate from write-time SHACL shapes or discovered data shapes. |
| Batched snapshot queries | The server generates entity lookups, cursor connections with `totalCount`, `node(id:)`, nested boolean filters (`and`, `or`, `not`), and deterministic ordering pinned to one snapshot commit. |
| Bounds and access control | Depth, fetch groups, and estimated nodes are bounded before execution. Every compiled SPARQL query enforces caller graph and triple access controls. |
| Protocol conformance | Supports GraphQL introspection, standard HTTP media types and status codes, and spec-compliant execution errors with null propagation. |

### Stored queries

Named, parameterized SPARQL queries live per dataset in `queries.json`, survive backups and clones, and are managed through `/$/queries/{ds}`, `/{ds}/queries/{name}`, `sparkles queries`, and `sparkles::stored` ([API.md](../API.md#stored-queries)).

Parameters declare types, defaults, allowed values, descriptions, example questions, and default output formats. Execution binds parameters as typed RDF terms through initial bindings rather than text substitution, sharing the same visibility rules, budgets, and rate limits as `/{ds}/sparql`. Every edit creates a version recording author, message, head commit, and chained digest with `If-Match` concurrency checks, and the MCP server exposes each stored query as a tool.

### Resource catalog

The server maintains metadata for external sources, vocabularies, and datasets in `resources.json` inside its data directory, managed by server administrators at `/$/resources` ([API.md](../API.md#resource-catalog), [C30](../specs/C30-resource-catalog/README.md)). The catalog stores provenance and metadata rather than raw RDF payloads.

| Capability | Behaviour |
|---|---|
| Immutable versions and DCAT 3 | Registered resource versions are immutable, and referencing imports or graph sources block deletion. Exports use JSON or RDF with DCAT 3, PROV-O, SPDX, VANN, and VoID terms. |
| Licence tracking and enforcement | SPDX expressions map to open, attribution, share-alike, and restricted tiers, propagating obligations to `NOTICE` files. Exports warn by default and refuse restricted or unknown data under `--license-policy enforce`. |
| Vocabulary namespaces | Each vocabulary owns its namespaces and prefixes uniquely per server. Dataset vocabulary headers compare against the catalog, and one request installs a vocabulary's prefixes and imported prefixes. |
| Source manager and staging | **Datasets → Sources**, the [source manager API](../API.md#source-manager), `sparkles source`, and `catalog_*` MCP tools register checksummed URLs, assemble recipes, install vocabulary bundles, and reload graphs. |

Source loads obey the outbound destination policy, stage files under the data directory with free-space checks, and replace target named graphs only after all checksums match. The load commit retains its manifest of pins and graph assignments so operators can inspect provenance or reload prior states, and a newly created dataset remains available for retry if a load fails. Catalog import locks keep existing prefixes consistent with bundles under settings locks and prefix limits. Starter metadata lives in the [curated resource records](../examples/resource-catalog/README.md), and `sparkles source harvest` previews public catalog records.

### Linked-data publishing

A server publishes its own catalog resources and datasets under the caller's current dataset, graph, and triple grants, resolving IRIs under hosted vocabulary namespaces and configured version IRIs ([API.md](../API.md#linked-data-publishing), [C32](../specs/C32-linked-data-publishing/README.md)). Public-hub operation remains [deferred in C32](../specs/C32-linked-data-publishing/SPEC.md#outcome).

| Capability | Behaviour |
|---|---|
| Content negotiation | `/$/ld`, `/$/ld/ns/{prefix}`, and `/$/ld/ns/{prefix}/{*local}` negotiate HTML, Turtle, JSON-LD, RDF/XML, and N-Triples with `Vary: Accept`, answering `303 See Other` to `/$/ld/doc` for slash IRIs and `200 OK` for hash IRIs. |
| Versioned snapshots and recipes | Versions setting `versionIri` and `snapshot` resolve to pinned snapshots or commits with Memento headers. `/$/resources/{id}/recipes` exports Apache `.htaccess`, w3id, and PURL redirect rules. |
| Authorization and safety | Lookups, redirects, HTML pages, and bounded `DESCRIBE` responses enforce caller read grants and query budgets. Unauthorized or missing IRIs return `404`, and HTML escapes values under a script-free CSP. |
| Ontology documentation | `/$/ontology/{ds}/doc` and `/$/ld/resources/{id}/doc` generate offline-exportable HTML grouping asserted hierarchy, definitions, usage, and examples under the redistribution licence policy. |
| Catalog search and OLS4 | Searches readable resources by label, synonym, definition, or identifier with lexical or trigram vector ranking, facets, and autocomplete. An OLS4 REST subset serves under `/ols4/api`. |

## Access control and security

Authentication is disabled by default. When enabled via `serve --auth-config`, access is denied unless explicitly granted ([API.md](../API.md#authentication-and-access-control), [C09](../specs/C09-dataset-access-control.md)).

Every authenticated request resolves its caller, checks dataset and endpoint grants, and executes against a filtered view that hides forbidden graphs and triples. Queries, search, and writes share one engine over that view so no read path bypasses policy. Rust callers prepare the same view under explicit memory and deadline limits as a `PreparedView`, detailed under [read-view preparation limits](#read-view-preparation-limits).

### Authentication, sessions, and transport

Grants assign `read`, `write`, or `admin` per dataset name or pattern alongside server-wide `metrics`, `federate`, and `server-admin` permissions. Datasets hidden from a caller return `404`.

| Mechanism | Details |
|---|---|
| Identity providers | Supports HTTP Basic with argon2id hashes, scoped revocable API tokens, OIDC with Authorization Code and PKCE plus back-channel logout, JWKS JWTs with key rotation, Cloudflare Access, and trusted forward-auth proxies with group-to-role mapping. |
| CLI sign-in | `sparkles auth login` authenticates the CLI via browser loopback or device code flows. |
| Consistent policy reloads | Requests overlapping a policy reload, token reissue, or group change re-evaluate against current state and return `503` (`authority-changed`, `Retry-After: 1`) without consuming `preauth` limits. |
| Scoped revocation | Stale password checks never repopulate caches or sessions. Logout, eviction, expiry, and revocation terminate only the affected credential's active streams (`access-changed`), leaving other callers untouched. |
| OAuth 2.1 for MCP | With OIDC and `serve --mcp`, `/$/mcp` publishes RFC 9728 metadata, verifies audience, and emits `insufficient_scope` challenges for `sparkles:read`, `sparkles:update`, and `sparkles:admin` ([API.md](../API.md#oauth-for-the-mcp-endpoint)). |
| TLS and browser hardening | `serve --tls-cert --tls-key` enables rustls HTTPS, HTTP/2 via ALPN, and live certificate reload. Session cookies enforce CSRF and CORS protections. |
| Rate limits and outbound policy | Per-client GCRA rate limits and concurrency caps reload on `SIGHUP` and return `429` or `503` with `Retry-After` and `RateLimit` headers. A `preauth` stage throttles failed logins per IP and IPv6 `/48` before password hashing. |
| Audit logging | Dataset and branch administration emit `INFO` records under `sparkles::audit` with actor, operation, clone source commits, and bounded failure codes. Local CLI and scratch-branch audit events live in the [operations guide](../operations/README.md#observability). |

Outbound requests from `SERVICE`, `LOAD`, imports, embeddings, model providers, and notifications all share one [outbound network policy](../USAGE.md#outbound-requests-service-and-load).

### Graph and triple protections

Sparkles enforces access control uniformly across queries, search, schema reports, diffs, change feeds, Graph Store requests, stored queries, MCP tools, and RDFS on read. Callers with unrestricted access retain standard query plans and caches.

#### Graph and endpoint grants

Grants restrict callers to selected named graphs, selected endpoints, or both ([API.md](../API.md#graph-level-access-control), [C12](../specs/C12-graph-access-control.md)). Hidden graphs behave as absent on every read path, and writes targeting unpermitted graphs fail before committing.

#### View grants

Naming an incremental view as `view:{name}` in a grant's `endpoints` declassifies that view for the grantee without opening an endpoint, adding a graph, or raising access levels. Other callers read a view only when their grants cover every quad or contain the view principal's grants, and every refusal or declassified read is audited ([API.md](../API.md#incremental-views), [F13](../specs/F13-incremental-views-and-provenance.md#view-access-by-grant-containment)).

#### Triple protections

Protection rules hide triples by predicate, subject class, graph, or a SPARQL pattern bound with the caller's username, roles, and groups, and grants lift named protections selectively ([API.md](../API.md#protections-of-triples), [C12b](../specs/C12b-triple-access-control.md)). Statistics, path search, full-text and vector search, `DESCRIBE`, schema reports, diffs, stored queries, MCP tools, and RDFS on read all respect visible triples, and writes of protected triples are refused.

### Read-view preparation limits

Rust callers prepare graph, predicate, and class permission masks under explicit memory, deadline, and cancellation budgets through `GraphAccess::masked_controlled` and `Preparation` ([C29](../specs/C29-bounded-view-preparation/README.md)).

#### Memory and concurrency controls

`Control` propagates cancellation and deadlines across binding, scans, vocabulary decoding, class closure, ordering, and supported guard providers. The memory cap accounts for temporary peaks and retained mask storage, including copied delta nodes while excluding the caller's shared input snapshot and delta so a ~40 MB cap admits a mask over a 100,000-quad delta. Cached masks must fit the cap, `with_no_wait(true)` refuses contested locks, refused calls return no partial view, delta vocabulary lookups use single index probes, and cold masks build all seven permutations in parallel.

#### Ownership contract and deduplication

`PreparedView` owns its retained-state reservations and exposes non-escaping policy predicates, metadata accessors, and `PreparedView::read_source` rather than a cloneable raw snapshot or `GraphAccess`. `BoundEvidenceView` follows the same boundary through `BoundEvidenceView::read_source` and `BoundEvidenceView::prepare_view`, keeping its evidence view, reservation, store instance, and weak policy identity while live. Already-masked snapshots are refused unless the requested policy hides no triples.

Base-snapshot deduplication tables hold only non-owning weak references, separate controlled `masked_controlled` slots from legacy `GraphAccess::masked` slots so legacy callers cannot acquire paid masks, and prune dead entries on drop and subsequent lookups. A `GraphAccess` created via `GraphAccess::bound` carries view identity across top-level and nested rules, refusing mismatched commits, stores, uncommitted views, or masked derivatives. Unbound builders (`Access::view`, `Grants::graphs`, `guard::apply`) construct reusable policies outside a budget before binding, while legacy unbudgeted helpers (`GraphAccess::masked`, `WriteTxn::read_view`) stay outside `Preparation`. Preparation caps do not cover later query execution or shared caches.

#### Guard providers and remaining adoption

Guard providers implement `GuardDecision::exempt_controlled` over a scoped `GuardSnapshot` so physical snapshots cannot escape preparation, defaulting to `Unsupported` rather than running legacy callbacks. The built-in GraphRAG disclosure guard reads compatible indexes in place or builds a temporary local index, charging only returned exemptions and skipping repeated `(graph, footprint)` rows.

Arbitrary protection-pattern planning and unresolved providers nested inside triple rules or protection graph definitions remain outside the bounded helper, while static nested guards work. Evidence resolution and C25 exact references use controlled preparation, whereas guarded `Dataset` queries and U02 readers remain tracked under roadmap [item 395](../ROADMAP.md). Release diagnostics live in the [C29 Outcome](../specs/C29-bounded-view-preparation/SPEC.md#outcome).

## Configuration and usage

| Topic | Reference |
|---|---|
| Hybrid CPU thread placement and outbound network policy | [Threads on hybrid processors](../USAGE.md#threads-on-hybrid-processors), [Outbound requests](../USAGE.md#outbound-requests-service-and-load) |
| Service description and OpenAPI | [Service description](../API.md#service-description), [OpenAPI description](../API.md#openapi-description) |
| GraphQL, stored queries, and resource catalog | [GraphQL](../API.md#graphql), [Stored queries](../API.md#stored-queries), [Resource catalog](../API.md#resource-catalog) |
| Authentication, OAuth for MCP, and graph/triple access control | [Authentication and access control](../API.md#authentication-and-access-control), [OAuth for MCP](../API.md#oauth-for-the-mcp-endpoint), [Graph access control](../API.md#graph-level-access-control), [Triple protections](../API.md#protections-of-triples) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### Server, access control and operations

| Area | Current limitation | Roadmap |
|---|---|---|
| Metrics and Fuseki parity | Sparkles omits JVM metrics, restricts assembler payloads to single-dataset settings, and sets direct Graph Store naming only at startup via `--gsp-direct-naming`. | [Item 76](../ROADMAP.md) |
| Missing ARQ extensions | `js:`, `afn:context`, `lfn:`, `JSON` query form, `EXISTS { … }` group element, multi-argument `AGG`, no-op `afn:print`/`afn:execTime`, and code-point `afn:collation` are unsupported. | [Item 69](../ROADMAP.md) |
| Access control limits | Change feeds refuse callers with data-dependent triple protections. Protections hide triples rather than IRIs referenced inside visible triples. | [Item 75](../ROADMAP.md) |
| GraphQL limits | GraphQL lacks mutations, subscriptions, persisted queries, `persistedOnly`, and a web UI page. Nested lists lack connections, nested `first` slices late, and blank-node parents expand into `UNION` branches. | [Item 37](../ROADMAP.md) |
| Stored query limits | `sparkles queries` operates on a database directory only, the UI merges private and shared lists, Python omits stored updates, and the JVM binding omits list parameters and stored updates. | [Item 1355](../ROADMAP.md) |
| Resource catalog and mirrors | Content-addressed storage, mirrors, and update monitoring remain open. Catalog access stays restricted to server administrators, and Croissant export remains planned. | [Items 458, 526](../ROADMAP.md) |
| Catalog licences and downloads | Licence gates for catalog search, OLS4 discovery, and offline repository copies remain open alongside interrupted-download resume and pruned-commit attribution. | [Items 1390, 1391, 1470, 1471](../ROADMAP.md) |
| Git sync and gate suites | Git sync route ownership, storage roots, import memory, leases, and webhook limits remain open. Gate suites run SHACL, ShEx, diagnostics, and queries without lint or general merge proposals. | [Items 1138, 1139, 1600–1604](../ROADMAP.md) |
| Hybrid-core scheduling | Performance-core pinning covers only Linux kernels exposing `/sys/devices/cpu_core/cpus` and `/sys/devices/cpu_atom/cpus`, tuned on one Intel processor. Other hybrid CPUs and macOS are uncovered. | [Item 576](../ROADMAP.md) |
| Replication and live encryption | Sparkles uses a single primary writer on local disk with single-dataset [asynchronous read replicas](../operations/README.md#replication) on `main`, without clustering, branch-family replication, synchronous quorum, or read-write replicas. Live RDF files on local disk remain unencrypted. | [Items 65, 66](../ROADMAP.md) |
| Backup scope and key management | Backups run per dataset without whole-server capture, retained-history capture, KMS/Vault key management, or age-recipient repositories. Default runtime secrets use a generated data-directory key. | [Items 61, 65](../ROADMAP.md) |

In-memory datasets cap retained catalog manifests at 128 entries and 16 MiB total, and GraphQL passes parent ids as terms rather than engine ids. An I/O failure while persisting a manifest requires reopening the dataset before further writes, and an unreadable retained manifest sidecar logs a warning and fails closed on unresolved visible data.

## Roadmap

Core design specifications for this area are [C09](../specs/C09-dataset-access-control.md), [C12](../specs/C12-graph-access-control.md), [C12b](../specs/C12b-triple-access-control.md), [C29](../specs/C29-bounded-view-preparation/README.md), [C30](../specs/C30-resource-catalog/README.md), [C32](../specs/C32-linked-data-publishing/README.md), [G08](../specs/G08-fuseki-configuration.md), and [X03](../specs/X03-openapi-and-completions.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) cover items 37, 51, 61, 65, 66, 69, 75, 76, 395, 458, 526, 576, 1138, 1139, 1355, 1390, 1391, 1470, 1471, and 1600–1604.
