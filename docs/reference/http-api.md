---
description: Route-indexed reference for the Sparkles HTTP and protocol API, covering SPARQL, Graph Store, admin, versioning, reasoning, search, MCP, and error status codes.
---

# HTTP and protocol API

Sparkles serves Apache Jena Fuseki compatible SPARQL 1.1, SPARQL 1.2, and Graph Store
Protocol routes under `/{ds}`, paired with administration, versioning, search, reasoning,
linked-data, and agent endpoints under `/$/`. Dataset names match `[A-Za-z0-9_.-]+`, and
JSON routes exchange `application/json`. Without `--auth-config`, routes stay open subject
to host and origin checks; with authentication enabled, every route enforces its declared
permission unless `anonymous` holds a grant. Full payload schemas live in
[API.md](../API.md) and the OpenAPI 3.1 specification.

## OpenAPI 3.1 description

```http
GET /$/openapi.json
GET /$/openapi.yaml
```

| Endpoint or CLI | Format | Permission | Caching and metadata |
|---|---|---|---|
| `GET /$/openapi.json` | JSON | `public` | Returns `ETag`; honors `If-None-Match` (`304 Not Modified`). |
| `GET /$/openapi.yaml` | YAML | `public` | YAML serialization of the same spec with `ETag`. |
| `sparkles openapi --format yaml` | JSON or YAML | Local CLI | Prints the specification offline without starting a server. |

Every operation declares `operationId`, `tags`, `x-sparkles-permission`, and
`x-sparkles-pagination`. Permission classes are `public`, `any caller`, `signed in`,
`web session`, dataset roles (`read`, `write`, `admin`), and server roles (`metrics`,
`federate`, `server-admin`).

## SPARQL, Graph Store, GraphQL, and Cypher

```http
GET|POST /{ds}/sparql
GET|POST /{ds}/query
POST     /{ds}/update
GET|HEAD|PUT|POST|DELETE /{ds}/data
GET|HEAD /{ds}/get
GET|HEAD|PUT|POST|DELETE /{ds}/{graph}
POST|PATCH /{ds}/patch
POST     /{ds}/upload
GET|POST /{ds}/explain
GET|POST /{ds}/queries/{name}
POST     /{ds}/mappings/{name}/run
GET|POST /{ds}/graphql
GET      /{ds}/graphql/schema
GET|POST /{ds}/cypher
GET      /{ds}/live
GET      /{ds}/live/ws
GET|PUT|POST|DELETE /{ds}/prefixes
```

Queries accept `at=` (commit, timestamp, or snapshot), `branch=`, `timeout=` (capped at
`--max-timeout`), `execution=auto|streaming`, and per-request budget parameters
(`memory-mb`, `spill-mb`, `max-rows`, `max-rows-produced`, `max-result-mb`). Conditional
writes honor `If-Match` and `If-None-Match`. Updates and uploads accept `dryRun=true` or
header `Sparkles-Dry-Run: true`.

| Route group | Permission | Protocol behavior |
|---|---|---|
| `/{ds}/sparql`, `/{ds}/query`, `/{ds}` | `read` | SPARQL 1.0 to 1.2 SELECT, ASK, CONSTRUCT, and DESCRIBE (`/{ds}` multiplexes Fuseki operations). |
| `/{ds}/update` | `write` | Atomic SPARQL Update with optional `dryRun=true` preview and commit message. |
| `/{ds}/data`, `/{ds}/get`, `/{ds}/{graph}` | `read` / `write` | Graph Store Protocol (`?default`, `?graph=IRI`); direct graph naming requires `--gsp-direct-naming`. |
| `/{ds}/patch`, `/{ds}/upload` | `write` | Atomic RDF Patch (`prev` check supported) and bulk RDF, CSV, or TSV upload. |
| `/{ds}/explain`, `/{ds}/temporal/select` | `read` | Logical and physical query plans (optional stats) and valid-time projected SELECT queries. |
| `/{ds}/queries/{name}`, `/{ds}/mappings/{name}/run` | `read` / `write` | Execute stored parameterized queries or stored R2RML/RML/YARRRML mappings. |
| `/{ds}/graphql`, `/{ds}/graphql/schema` | `read` / `write` | GraphQL queries, single-graph mutations (`write`), and schema inspection (admin under `/$/graphql/{ds}`). |
| `/{ds}/cypher` | `read` | Read-only openCypher query execution (settings at `GET|PUT /$/cypher/{ds}`). |
| `/{ds}/live`, `/{ds}/live/ws` | `read` | Incremental live-query and materialized view deltas over SSE or WebSocket. |
| `/{ds}/prefixes` | `read` / `write` | Read, replace, merge, or delete stored namespace prefixes. |

## Server health, administration, and dataset lifecycle

```http
GET|POST /$/ping
GET      /$/ready
GET      /$/ready/{ds}
GET      /$/health/primary
GET      /$/health/read
GET      /$/health/replica
GET|POST /$/server
GET      /$/server/memory
GET      /$/metrics
GET|POST /$/datasets
GET|POST|DELETE /$/datasets/{ds}
POST     /$/datasets/{ds}/clone
POST     /$/datasets/{ds}/rename
GET      /$/export/{ds}
GET|POST /$/stats
GET|POST /$/stats/{ds}
POST     /$/compact/{ds}
GET|PUT|DELETE /$/compaction/{ds}
GET      /$/tiering/{ds}
GET|PUT|DELETE /$/quota/{ds}
GET      /$/settings
GET      /$/settings/{ds}
GET|PUT|PATCH|DELETE /$/settings/{ds}/{kind}
GET|PUT|PATCH|DELETE /$/server/settings/{kind}
GET      /$/server/secrets
PUT|DELETE /$/server/secrets/{name}
GET      /$/running
GET|DELETE /$/running/{id}
GET      /$/tasks
GET|DELETE /$/tasks/{id}
GET      /$/views/{ds}
GET|PUT|DELETE /$/views/{ds}/{name}
POST     /$/views/{ds}/{name}/rebuild
GET      /$/view-graphs/{ds}
POST     /$/view-graphs/{ds}/declassify
POST     /$/format
POST     /$/lint
```

Long-running administrative operations return a task identifier tracked through `/$/tasks`.

| Route group | Permission | Purpose |
|---|---|---|
| `/$/ping`, `/$/ready`, `/$/ready/{ds}`, `/$/health/*` | `public` (`read` on `{ds}`) | Liveness, readiness, and primary or replica traffic probes. |
| `/$/server`, `/$/server/memory`, `/$/metrics` | `any caller` / `metrics` | Build info, memory pool report, and Prometheus text metrics. |
| `/$/datasets`, `/$/datasets/{ds}`, `clone`, `rename`, `/$/export/{ds}` | `any caller` / `read` / `admin` / `server-admin` | Dataset listing, creation, state changes, cloning, renaming, deletion, and `.spkx` export. |
| `/$/stats`, `/$/compact/{ds}`, `/$/compaction/{ds}`, `/$/tiering/{ds}`, `/$/quota/{ds}` | `read` / `admin` / `server-admin` | Fuseki statistics, compaction, segment tier inspection, and storage quotas. |
| `/$/settings*`, `/$/server/secrets*` | `read` / `admin` / `server-admin` | Layered configuration management, history, and sealed runtime model secrets. |
| `/$/running*`, `/$/tasks*` | `any caller` | Live query progress, query cancellation, and background task tracking or cancellation. |
| `/$/views/{ds}*`, `/$/view-graphs/{ds}*` | `read` / `admin` | Incremental view lifecycle, rebuilds, output graph inspection, and declassification. |
| `/$/format`, `/$/lint`, `/$/validate/{iri,data}` | `any caller` | Stateless SPARQL and RDF formatting, linting, and Fuseki-compatible syntax validation. |

## Commits, branches, snapshots, backups, and replication

```http
GET      /$/commits/{ds}
GET      /$/commits/{ds}/{reference}
GET      /$/commits/{ds}/timeline
GET      /{ds}/diff
GET      /{ds}/history
GET      /{ds}/changes
POST     /{ds}/sparql/diff
GET|POST /$/snapshots/{ds}
GET|DELETE /$/snapshots/{ds}/{name}
POST     /$/snapshots/{ds}/{name}/rebase
PUT|DELETE /$/snapshots/{ds}/{name}/text
GET|PUT  /$/history/{ds}
GET|POST|PATCH /$/branches/{ds}
GET|PATCH|DELETE /$/branches/{ds}/{name}
POST     /$/branches/{ds}/{name}/relink
GET|PUT  /$/gate/{ds}/{name}
GET      /$/gate/{ds}/{name}/runs
GET|POST /$/merge/{ds}
GET|POST /$/revert/{ds}
GET|POST /$/cherry-pick/{ds}
GET      /$/commit-graph/{ds}
GET|POST /$/change-requests/{ds}
GET|POST /$/merge-requests/{ds}
GET|PUT  /$/git-sync/{ds}/config
POST     /$/git-sync/{ds}/remotes/{remote}/sync
POST     /$/backup/{ds}
GET|POST /$/backups-list
GET|POST /$/backups/{ds}
GET|DELETE /$/backups/{ds}/{repo}/{backup}
POST     /$/backups/{ds}/{repo}/{backup}/verify
POST     /$/backups/{ds}/{repo}/{backup}/restore
GET|POST /$/repositories
GET|PUT|DELETE /$/repositories/{repo}
GET|POST /$/backup-policies
GET|PUT|DELETE /$/backup-policies/{policy}
GET      /$/replication/{ds}
POST     /$/replication/{ds}/{action}
```

Every committed write advances a gap-free commit number on its branch.

| Route group | Permission | Purpose |
|---|---|---|
| `/$/commits/{ds}*`, `/{ds}/{diff,history,changes}`, `/{ds}/sparql/diff` | `read` | Commit inspection, quad diffs, change logs, change feeds, and query-result diffs. |
| `/$/snapshots/{ds}*`, `/$/history/{ds}` | `read` / `admin` | Named snapshot pins, snapshot rebasing, snapshot text indexes, and retention policies. |
| `/$/branches/{ds}*`, `/$/gate/{ds}/*`, `/$/{merge,revert,cherry-pick}/{ds}`, `/$/commit-graph/{ds}` | `read` / branch roles | Zero-copy branches, merge gates, three-way merge, revert, cherry-pick, and commit DAG. |
| `/$/change-requests/{ds}*`, `/$/merge-requests/{ds}*`, `/$/vocabularies/{ds}` | `read` / branch roles | Governed vocabulary change requests, general branch merge requests, reviews, and merges. |
| `/$/git-sync/{ds}*` | `admin` / webhook | Git remote sync configuration, manual sync triggers, and inbound webhooks. |
| `/$/backup*`, `/$/repositories*`, `/$/backup-policies*` | `read` / `admin` / `server-admin` | Fuseki N-Quads dumps, deduplicated encrypted repositories, verification, restores, GC, and schedules. |
| `/$/replication/{ds}*` | `read` / `server-admin` | Replication status, commit stream, and actions (`promote`, `demote`, `pause`, `resume`, `reseed`, `follow`). |

## Search, vector, spatial, and graph algorithms

```http
GET|PUT|DELETE /$/text/{ds}
POST     /$/text/{ds}/rebuild
GET|POST /{ds}/text
GET      /$/vector/{ds}
GET|PUT|DELETE /$/vector/{ds}/{name}
POST     /$/vector/{ds}/{name}/rebuild
POST     /$/vector/{ds}/{name}/reembed
POST     /$/vector/{ds}/{name}/recall
GET|POST /$/vector/{ds}/{name}/projection
GET      /$/vector-projections/{ds}
GET|PUT|DELETE /$/geo/{ds}
POST     /$/geo/{ds}/rebuild
GET      /{ds}/geo
POST     /$/geo/convert
GET      /$/algo/{ds}/projections
GET|PUT|DELETE /$/algo/{ds}/projections/{name}
POST     /$/algo/{ds}/run
POST     /$/algo/{ds}/export
```

| Route group | Permission | Purpose |
|---|---|---|
| `/$/text/{ds}*`, `/{ds}/text` | `read` / `admin` | BM25F full-text index configuration, rebuilds, and keyword search. |
| `/$/vector/{ds}*`, `/$/vector-projections/{ds}` | `read` / `admin` | Filtered HNSW indexes, re-embedding, recall sampling, and 2D UMAP or PCA projections. |
| `/$/geo/{ds}*`, `/{ds}/geo`, `/$/geo/convert` | `read` / `admin` / `any caller` | GeoSPARQL spatial index lifecycle, bounding-box feature search, and WKT/GeoJSON conversion. |
| `/$/algo/{ds}/*` | `read` / `admin` / by op | Named CSR projections, graph algorithm runs (optional write-back), and Arrow projection export. |

## Reasoning, ontologies, validation, and forms

```http
GET|POST|DELETE /$/reason/{ds}
PUT|DELETE /$/reason/{ds}/auto
GET|PUT|DELETE /$/reason/{ds}/query
GET      /$/reason/{ds}/diagnostics
POST     /$/reason/{ds}/explain
POST     /$/reason/{ds}/justify
GET      /$/reason/{ds}/diff
GET|PUT|DELETE /$/rdfs/{ds}
GET      /$/schema/{ds}
GET      /$/schema/{ds}/{classes,predicates,shapes,constraints,profiles,diff}
GET      /$/ontology/{ds}
GET|POST /$/ontology/{ds}/axioms
GET      /$/ontology/{ds}/{entities,entity,hierarchy,individuals,search,term,diff}
POST     /$/ontology/{ds}/{check,classify,dl-query,guards,module,parse}
GET      /$/ontology/{ds}/classification
GET|PATCH /$/ontology/{ds}/imports
GET|PUT|DELETE /$/validation/{ds}
GET      /$/validation/{ds}/timeline
GET|POST /$/validation/{ds}/results
POST     /$/validation/{ds}/{backfill,introduced}
POST     /{ds}/shacl
POST     /{ds}/shex
GET      /$/forms/{ds}
POST     /$/forms/{ds}/check
POST     /$/forms/{ds}/save
```

| Route group | Permission | Purpose |
|---|---|---|
| `/$/reason/{ds}*`, `/$/rdfs/{ds}` | `read` / `admin` | Materialization, auto-refresh, query-time reasoning, RDFS-on-read, proofs, justifications, and entailment diffs. |
| `/$/schema/{ds}*` | `read` | Class, predicate, shape, constraint, profile discovery, and schema diffs. |
| `/$/ontology/{ds}*` | `read` / `write` / `admin` | OWL 2 summaries, axiom edits, classification, DL queries, locality modules, imports, and co-editing presence. |
| `/$/validation/{ds}*`, `/{ds}/shacl`, `/{ds}/shex` | `read` / `admin` | Write-time SHACL or ShEx guards, data quality history timelines, and on-demand validation. |
| `/$/forms/{ds}*`, `/$/skos/shapes` | `read` / branch `write` | Shape-driven editing form generation, draft validation, and commit saves. |

## Resource catalog and linked-data publishing

```http
GET|POST /$/resources
GET|PUT|DELETE /$/resources/{id}
POST     /$/resources/{id}/versions
POST     /$/resources/{id}/install/{ds}
GET      /$/sources
POST     /$/sources/{ds}/load
GET      /$/ld
GET      /$/ld/doc
GET      /$/ld/search
GET      /$/ld/ns/{prefix}/{local}
GET      /ols4/api
GET      /ols4/api/search
GET      /ols4/api/select
GET      /ols4/api/suggest
GET      /ols4/api/ontologies
GET      /ols4/api/ontologies/{id}/terms/{iri}
```

| Route group | Permission | Purpose |
|---|---|---|
| `/$/resources*`, `/$/sources*`, `/$/source-grants` | `admin` / `server-admin` | Checksum-pinned catalog resources, license policies, source manifests, and deterministic dataset loading. |
| `/$/ld*`, `/$/ontology/{ds}/doc` | `read` | Content-negotiated linked-data dereferencing, HTML or RDF resource views, and namespace resolution. |
| `/ols4/api*` | `read` | Ontology Lookup Service v4 compatible search, suggestion, ontology listing, and term lookup endpoints. |

## Authentication, MCP, Ask, memory, and jobs

```http
GET      /$/auth/config
GET      /$/whoami
POST     /$/auth/login
POST     /$/auth/logout
GET      /$/auth/oidc/login
GET      /$/auth/oidc/callback
POST     /$/auth/oidc/backchannel-logout
GET      /$/auth/oidc/frontchannel-logout
POST     /$/auth/device
POST     /$/auth/token
POST     /$/auth/cli/authorize
GET|POST /$/auth/tokens
DELETE   /$/auth/tokens/{id}
GET|POST|DELETE /$/mcp
GET      /.well-known/oauth-protected-resource
POST     /{ds}/ask
POST     /{ds}/sparql/explain
GET|DELETE /$/asks/{ds}
POST     /$/asks/{ds}/{id}/feedback
POST     /{ds}/recall
POST     /{ds}/memory/brief
GET      /$/memory/{ds}
GET      /$/memory/{ds}/inbox
POST     /{ds}/claims
POST     /{ds}/claims/{resolve,review,withdraw,identities,dependents}
GET|POST /$/jobs/{ds}
GET      /$/jobs/{ds}/{id}
POST     /$/jobs/{ds}/{id}/{renew,publish,fail,cancel,retry}
GET|POST /$/watches
GET      /$/notifications
```

| Route group | Permission | Purpose |
|---|---|---|
| `/$/auth/*`, `/$/whoami` | `public` / `signed in` / `server-admin` | Session login, OIDC authorization code and logout flows, RFC 8628 device login, and scoped bearer tokens. |
| `/$/mcp`, `/.well-known/oauth-protected-resource` | `any caller` / `public` | Streamable HTTP MCP JSON-RPC endpoint and OAuth 2.1 protected-resource discovery metadata. |
| `/{ds}/ask`, `/{ds}/sparql/explain`, `/$/asks/{ds}*`, `/$/models*` | `read` / `admin` | Grounded natural-language Q&A, query explanation, session history, feedback, and model usage. |
| `/{ds}/recall`, `/{ds}/memory/brief`, `/$/memory/{ds}*`, `/{ds}/claims*` | `read` / `write` | Cited agent memory recall, briefs, review inboxes, and evidence claim workflows. |
| `/$/jobs/{ds}*`, `/$/watches*`, `/$/notifications` | `read` / `write` / `admin` | Durable worker jobs, change watches, and outbound webhook, ntfy, or email delivery status. |

## Error envelope and status codes

Non-2xx HTTP responses return JSON with `error` and `requestId` (matching the `X-Request-Id`
response header). Redirects (`302`, `303`), `304`, and `HEAD` carry no body. Validation
rejections (`422`) return `text/turtle` when the request sends `Accept: text/turtle`.
GraphQL (`/{ds}/graphql`) and MCP (`/$/mcp`) use GraphQL `errors` and JSON-RPC error
envelopes instead.

```json
{
  "error": "human-readable message",
  "detail": "optional additional context",
  "code": "optional-machine-code",
  "line": 1,
  "column": 12,
  "requestId": "0194..."
}
```

| Status | Meaning | Common machine codes and headers |
|---|---|---|
| `400` | Parse error, invalid parameter, or nesting cap (`256` brackets, `1024` algebra, `4000` plan, `256` triple-term). | Includes `line` and `column` when available. |
| `401`, `403` | Missing or invalid credentials (`401`) or insufficient permission (`403`). | `403` also returned for refused open-server CORS writes. |
| `404` | Unknown dataset, route, snapshot, commit, or resource. | None. |
| `405` | HTTP method not allowed on the route. | `Allow` header. |
| `408` | Query, update, or formatting timeout exceeded. | None. |
| `409` | Conflict: duplicate name, locked setting, or deletion of a declared dataset. | `locked-by-config`, `declared-dataset`. |
| `410` | Commit existed, but historical state expired. | `history-gone`. |
| `412` | Failed `If-Match`, `If-None-Match`, or RDF Patch `prev` precondition. | `precondition-failed`, `prev-mismatch`. |
| `413` | Request body or decompressed input exceeds server limit. | None. |
| `415` | Unsupported `Content-Type` or `Content-Encoding`. | None. |
| `421` | Unrecognized `Host` header on an unauthenticated server. | None. |
| `422` | SHACL or ShEx guard rejection, reasoning overflow, or unformattable input. | `reasoning-budget`, `reasoning-rules`. |
| `429` | Per-client rate limit exceeded. | `Retry-After`, `RateLimit`. |
| `501` | Feature omitted from build or unsupported on target dataset. | None. |
| `503` | Cancelled, concurrency cap, failed WAL write (writes blocked until restart), or restore active. | `dataset-restoring` (`Retry-After: 5`), admission (`Retry-After: 1`). |
| `507` | Query memory or spill budget, dataset quota, or free-disk reserve exceeded. | Body identifies budget (for example `outbound-bytes`). |
| `500` | Unexpected internal error. | Check `requestId` in server logs. |

Complete nesting caps and backup error codes live in [API.md](../API.md#errors).
