---
description: Fuseki's HTTP protocols and admin API, GraphQL, stored queries, the resource catalog, and access control over datasets, graphs and triples.
---

# Server and security

One `sparkles` binary serves SPARQL, Fuseki admin routes, GraphQL, stored queries, the
resource catalog, linked data and MCP behind dataset-, graph-, branch- and triple-level
access control. Core protocol and security support is complete, with these limits: GraphQL
has no subscriptions or persisted queries, native servers cannot load Java plugins,
automatic remote catalog mirroring is deferred, linked-data publishing covers server-local
resources, and change feeds refuse data-dependent triple protections. See [migrating from
Fuseki](../USAGE.md#migrating-from-fuseki) for configuration and data conversion.

```mermaid
flowchart TD
    clients["HTTP, Fuseki, GraphQL, and MCP"] --> auth["Authentication (OIDC, Bearer, mTLS, Basic)"]
    auth --> acl["Dataset, Graph, and Triple Access Control"]
    acl -->|"unauthorized"| refuse["Refuse (401, 403, or 404)"]
    acl -->|"granted"| guard["Disclosure Guard and PreparedView"]
    guard --> engine["Query and Write Engine"]
```

## Server and protocols

Start the [HTTP server](../../README.md#http-query) with the `books` demo dataset on
loopback, then verify it from a second terminal:

```sh
curl --fail --get http://127.0.0.1:3030/books/sparql \
  -H 'Accept: application/sparql-results+json' \
  --data-urlencode 'query=ASK { ?book <https://example.org/title> ?title }'
```

The query returns `"boolean": true`. A `false` answer can also mean hidden graphs or
missing grants; verify [graph access](#graph-and-triple-protections).

### SPARQL protocol and Fuseki compatibility

| Operation | Route (`books`) | Behaviour |
|---|---|---|
| Query / update | `/books/sparql`, `/books/update` | Jena [HTTP clients](../USAGE.md#fuseki-and-jena-clients); updates require write grants. |
| Graph Store | `/books/data?default`, `?graph=IRI` | GET/PUT; direct URL naming requires `--gsp-direct-naming`. |
| Upload / patch | `/books/upload`, `/books/patch` | RDF uploads and text or binary [RDF Patch](../API.md#applying-rdf-patch). |
| [Reviewed write](../API.md#reviewed-updates-and-uploads) | `/books/update`, `/books/upload` | Checks branch and head under writer lock. |
| Service Description | `GET /books/sparql` (no query) | Filtered by caller grants ([API.md](../API.md#service-description)). |
| Dataset admin | `/$/datasets` | Supports [accepted assemblers](../API.md#datasets-admin). |

Servers publish [OpenAPI 3.1](../API.md#openapi-description) at `/$/openapi.json` and
`/$/openapi.yaml`, matching `sparkles openapi`. Check Fuseki configuration translation
before startup:

```sh
sparkles config check fuseki fuseki-config.ttl
```

UI previews beyond CSV imports and merges, plus remote CLI bulk previews, remain open on
the roadmap.

### GraphQL

Install an SDL schema with RDF mapping directives at `/$/graphql/{ds}` or via
[`sparkles graphql`](../USAGE.md#graphql). The `/{ds}/graphql` endpoint runs at one
commit under caller grants, enforcing depth and node budgets with introspection,
boolean filters and cursor pagination ([API.md](../API.md#graphql)). A schema can
enable [mutations](../API.md#graphql-mutations), which run as one validated write per
request. [Stored GraphQL queries](../API.md#stored-graphql-queries) run by name, and
`persistedOnly` limits readers to them. The web UI's [GraphQL page](../visualization/explore-and-query.md#graphql-page)
runs requests and edits the schema.

### Stored queries

Manage versioned definitions at `/$/queries/{ds}` (`If-Match` on edits) or with the
[stored query CLI](../USAGE.md#stored-queries), and invoke them at `/{ds}/queries/{name}`.
Parameters bind RDF terms under caller grants and budgets. A stored update can require
ASK or SHACL [preconditions](../API.md#guarded-stored-updates), pin its head and definition
and write only to a branch for review. A stored query can define a
[governed metric](../API.md#governed-metrics) with an approved version and a grain that
prevents double counting. Definitions live in
`queries.json`, survive backups and clones, and expose MCP tools
([API.md](../API.md#stored-queries)).

### Resource catalog

The catalog holds sources, unique-namespace vocabularies, immutable versions and datasets at [`/$/resources`](../API.md#resource-catalog), exporting JSON or DCAT 3,
PROV-O and SPDX RDF (`--license-policy enforce` blocks restricted or unknown licences).
Sources stage and verify through the **Sources** page of the web UI, `sparkles source` or `catalog_*`
MCP tools ([API.md](../API.md#source-manager), [example](../examples/resource-catalog/README.md));
loading replaces selected graphs. [Catalog grants](../API.md#catalog-grants) make a
resource read-only or read-write for a user, role, group or token. Other callers cannot
tell it from one that does not exist, and by default only server administrators have
access. [Usage and storage reports](../API.md#storage-accounting) show the graphs that use a
resource and the bytes it stores.

The [source manager](../API.md#source-manager) keeps verified files as shared zstd chunks,
resumes HTTP and S3 downloads and reads allowlisted Unix files. Openly fetched files serve
every dataset and URL with the same digest. Credentialed, restricted, S3 and local files
serve only the URLs that fetched them. The operator sets storage quotas, pins, S3 buckets
and file roots on `serve`, which refuses a root that overlaps its own data. File sources on
Windows are item [1813](../ROADMAP-DETAILS.md#tier-3-big-bets).
Graph provenance survives commit pruning. Restricted sources require acceptance.
Restricted HTTP downloads also require an operator bearer token. Review branches
record proposed vocabulary locks with diffs and licence verdicts, and catalog search and
OLS4 apply redistribution policy to authorized results only.

[Checks](../API.md#source-checks) ask an origin for new versions on request or on a schedule
and propose what they find. A [mirror](../API.md#source-mirrors) is a graph that only
promotions of a catalog version write, each in one commit that survives a restart. A mirror
does not follow a schedule by itself, and a promotion larger than the memory of a
transaction is item [1816](../ROADMAP-DETAILS.md#tier-3-big-bets).

The [Sources page](../visualization/README.md#sources) of the web UI registers sources, loads
them with visible progress, promotes mirrors and retires versions. It shows each caller only
the records and controls of that caller's grants.

![Sources catalog listing versioned vocabularies and datasets, storage savings across shared compressed chunks, and licence acceptance badges.](../images/sources-catalog.png)

![Gene Ontology source detail scrolled to its upstream check schedule, proposed release version, dataset usage totals, and mirror promotion status.](../images/sources-upstream.png)

### Linked-data publishing

[Hosted namespaces](../USAGE.md#publishing-linked-data) serve local catalog resources and
datasets at `/$/ld` under caller grants, negotiating HTML, Turtle, JSON-LD, RDF/XML and
N-Triples (`303` for slash IRIs, `200` for hash IRIs, Memento headers for pinned
`versionIri`). [API.md](../API.md#linked-data-publishing) covers Apache, w3id and PURL
redirects, offline HTML docs, faceted search and the `/ols4/api` subset.

## Access control and security

Loopback binds run with full local permissions by default. Enable `serve --auth-config`
before [network exposure](../USAGE.md#network-exposure); anonymous callers then receive
`[anonymous]` grants only (default none), and invalid credentials return `401`.

```mermaid
flowchart TD
    req["Incoming request"] --> auth["Authentication"]
    subgraph guards["Policy and outbound guards"]
        union["Unioned role and user grants"]
        filter["Graph, branch, and triple protections"]
        fed["federate grant and private-IP check"]
    end
    auth -->|"invalid"| refuse["Refuse (401, 403, or 404)"]
    auth --> union
    union --> filter
    filter -->|"denied"| refuse
    filter --> data["Dataset snapshot"]
    data --> out{"Outbound SERVICE or LOAD?"}
    out -->|"yes"| fed
    fed -->|"denied"| refuse
    fed -->|"allowed"| remote["Remote endpoint"]
```

Requests pass authentication, unioned grants, and protection rules before reaching a
snapshot; outbound `SERVICE` and `LOAD` calls additionally pass the `federate` grant
and host or private-IP checks before contacting a remote endpoint.

### Authentication, sessions, and transport

Sparkles supports Basic, scoped tokens, OIDC, Cloudflare Access, trusted proxies and TLS
client certificates ([API.md](../API.md#principals-and-credentials)) over hot-reloading
[TLS](../USAGE.md#tls). The listener speaks TLS 1.3 with a hybrid post-quantum key exchange
by default, and [TLS profiles](../USAGE.md#tls-profiles) offer pure ML-KEM, CNSA 2.0,
classical and legacy sets.

[Client certificates](../API.md#client-certificates) sign in holders of a CAC, a PIV card
or a YubiKey. The configuration selects the name to read, such as the DoD ID number or the
user principal name, and can require extended key usages and certificate policies. [CRL
files](../USAGE.md#client-certificates) revoke certificates. Once a CRL path is
configured, a missing or expired CRL fails closed. OCSP, opaque-token introspection and
Cloudflare group lookup are not implemented (roadmap item [63](../ROADMAP-DETAILS.md)).

Policy changes during auth can return `503 authority-changed`, and revoking a credential
closes its streams. Inspect [effective permissions](../API.md#permissions) before editing
grants.

| Caller | Request | Outcome |
|---|---|---|
| Anonymous, no grant | Query `/books/sparql` | `401` challenge |
| Signed in, no `books` grant | Query `/books/sparql` | `404` hides dataset |
| Read-only caller | Query / update | Visible matches / `403` |
| Writer with graph and update grant | Insert permitted triple | Commits if guard passes; guard edits need dataset admin |
| Dataset admin only | Create dataset | `403` (requires `server-admin`) |

User and role grants combine by union, so a narrower grant never restricts existing
access; token scopes narrow an owner's rights. Metrics scraping and outbound federation
([outbound policy](../USAGE.md#outbound-requests-service-and-load)) grant separately.
Read-only servers reject all writes even for administrators. HTTP MCP filters tools by
profile, enforces `sparkles:admin` scope challenges and requires `--mcp-allow-update` plus
write grants for updates ([over HTTP](../USAGE.md#over-http),
[OAuth](../API.md#oauth-for-the-mcp-endpoint), [memory grants](../USAGE.md#agent-memory-grants)).
Deployment checklists live in the [access control guide](../deploy/access-control.md).

Unexpected failures answer with a fixed message and a `requestId` to every caller, and
the server's log holds the cause ([internal errors](../API.md#internal-errors)). The status
routes of a failed view or vector index and of replication still show the text of the last
failure, which can name files of the server (item
[1792](../ROADMAP-DETAILS.md#pre-010-expanded-release-queue)).

### Graph and triple protections

Add this grant to the relevant `[[users]]` entry for a catalog reader without broader
role grants (grants union, so narrower entries never override wider access):

```toml
[[users.grants]]
dataset = "books"
level = "read"
graphs = ["urn:catalog:public"]
endpoints = ["query", "gsp-r"]
```

Default-graph queries then see an empty graph; query the granted graph explicitly:

```sparql
ASK { GRAPH <urn:catalog:public> { ?book <https://example.org/title> ?title } }
```

| Caller | Request | Outcome |
|---|---|---|
| Catalog reader | Query or GET `urn:catalog:private` | Empty matches / `404` |
| Reader on other endpoints | Call ungranted endpoint | `403` |
| Graph/triple-restricted reader | `/{ds}/shacl` or `/{ds}/shex` | `403` (prevents data leaks) |
| Restricted writer | Write outside grant / fail guard | `403` / `422` (no detail report) |
| Reader with `view:title-count` | Read view via `query` | Returns view; private inputs stay hidden |

[Graph grants](../API.md#graph-level-access-control) name the default graph explicitly
(wildcards exclude it). [Triple protections](../API.md#protections-of-triples) filter by
predicate, subject class, graph or caller-bound pattern, though visible triples can still
mention IRIs from hidden facts. Named [view grants](../API.md#incremental-views) open no
endpoint alone; without one, reads need full coverage or matching view-principal grants
(`403 view-access`, audited). Partial-grant text search scores only authorized matches, and
change feeds refuse data-dependent triple protections.

### Replication grants

Asynchronous [read replicas](../operations/README.md#replication) authenticate with a
mutual-TLS peer certificate in `--peer-roster-file` or `[[peers]]`, or a grant allowing
whole-dataset `read` access on `replication` (graph-restricted grants cannot replicate):

```toml
[[users.grants]]
dataset = "books"
level = "read"
endpoints = ["replication"]
```

### Read-view preparation limits

Restricted Rust `Dataset` queries with a memory limit, pool or grant share their
[preparation budget](../specs/C29-bounded-view-preparation/README.md) with execution,
covering graph selection, protection patterns and retained masks. Local `SERVICE` cursors
charge the calling query, and cancellation and deadlines apply throughout. Providers that
cannot account for work or retained state refuse the read; a timeout or cancellation token
alone keeps the ordinary query path. Unrestricted reads need no permission view.

`GraphAccess::masked_controlled` accepts an explicit `Preparation`. The returned view
retains the reservations, bound [graph policy](../ARCHITECTURE.md#engine-enforced-access-control)
and triple mask. Consumers reading the snapshot directly must apply the graph policy.
[SHACL forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
use the same controls for physical reads.

## Configuration and usage

See [server flags](../USAGE.md#serve-options),
[runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime),
[route permissions](../API.md#route-permissions) and
[observability](../operations/README.md#observability).
