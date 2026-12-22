---
description: Domain-indexed reference for the Sparkles HTTP API, covering Fuseki-compatible SPARQL and Graph Store endpoints, admin routes, error contracts, and OpenAPI 3.1.
---

# HTTP API reference

Sparkles exposes a Fuseki-compatible SPARQL 1.1 and Graph Store Protocol interface under
`/{ds}` alongside administrative, versioning, search, reasoning, and agent extensions
under `/$/`. Dataset names match `[A-Za-z0-9_.-]+`, and JSON endpoints use
`application/json`. Without `sparkles serve --auth-config`, all routes are open subject to
local host and origin checks. With authentication enabled, every route enforces the
permission level listed below unless `anonymous` holds a grant.

For complete JSON request and response payloads, header rules, and pagination contracts,
consult the [complete HTTP API specification](../API.md) or the machine-readable
OpenAPI 3.1 document.

## OpenAPI 3.1 specification

Sparkles publishes its full route, parameter, security, and schema definitions as an
OpenAPI 3.1 document.

| Interface | Format | Access | Notes |
|---|---|---|---|
| `GET /$/openapi.json` | JSON | `public` | Carries `ETag` and supports `If-None-Match` (`304`). |
| `GET /$/openapi.yaml` | YAML | `public` | Same specification serialized as YAML with `ETag`. |
| `sparkles openapi [--format yaml]` | JSON or YAML | Local CLI | Prints the specification without starting a server. |

Each operation includes `operationId`, `tags`, `x-sparkles-permission`, and
`x-sparkles-pagination` for paged listings. Permission values are `public`, `any caller`,
`signed in`, `web session`, dataset roles (`read`, `write`, `admin`), and server roles
(`metrics`, `federate`, `server-admin`).

## Fuseki-compatible SPARQL and Graph Store

Dataset endpoints accept standard SPARQL Query, SPARQL Update, Graph Store, and RDF Patch
requests. Queries accept `at=` for point-in-time reads, `timeout=` up to `--max-timeout`,
`execution=auto|streaming`, and per-request budget caps (`memory-mb`, `spill-mb`, `max-rows`,
`max-rows-produced`, `max-result-mb`). Conditional writes honor `If-Match` and
`If-None-Match` against dataset entity tags.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/{ds}/sparql`, `/{ds}/query` | `GET`, `POST` | `read` | Execute SPARQL SELECT, ASK, CONSTRUCT, or DESCRIBE queries. |
| `/{ds}/update` | `POST` | `write` | Execute SPARQL Update operations; supports `dryRun=true` (or `Sparkles-Dry-Run: true`) previews and commit messages. |
| `/{ds}/data` | `GET`, `HEAD`, `PUT`, `POST`, `DELETE` | `read` / `write` | SPARQL 1.1 Graph Store Protocol for default (`?default`) and named (`?graph=IRI`) graphs. |
| `/{ds}/get` | `GET`, `HEAD` | `read` | Read-only Graph Store alias. |
| `/{ds}/{graph}` | `GET`, `HEAD`, `PUT`, `POST`, `DELETE` | `read` / `write` | Direct-naming Graph Store route when `--gsp-direct-naming` is enabled. |
| `/{ds}` | `GET`, `HEAD`, `POST`, `PUT`, `DELETE` | by operation | Fuseki-compatible multiplexed dataset endpoint dispatched by content type and query parameters. |
| `/{ds}/patch` | `POST`, `PATCH` | `write` | Apply an RDF Patch transaction; checks `prev` commit header when supplied. |
| `/{ds}/upload` | `POST` | `write` | Bulk upload RDF, CSV, or TSV payloads with optional mapping parameters. |
| `/{ds}/explain` | `GET`, `POST` | `read` | Return the logical and physical query plan without or with execution statistics. |
| `/{ds}/queries/{name}` | `GET`, `POST` | `read` | Run a stored parameterized SPARQL query. |
| `/{ds}/graphql`, `/{ds}/graphql/schema` | `GET`, `POST` | `read` | Execute read-only GraphQL queries or retrieve the dataset's GraphQL schema. |
| `/{ds}/live` | `GET` | `read` | Stream incremental updates for a live query or materialized view. |
| `/{ds}/prefixes` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `write` | Read, bind, or delete dataset namespace prefixes. |

See [Per-dataset SPARQL protocol](../API.md#per-dataset-sparql-protocol-fuseki-compatible),
[Stored queries](../API.md#stored-queries), [Incremental views](../API.md#incremental-views),
and [GraphQL](../API.md#graphql) for media types, query parameters, and response bodies.

## Server health, admin, and dataset lifecycle

Server and dataset lifecycle routes live under `/$/`. Long-running maintenance operations
return a task identifier tracked under `/$/tasks`.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/ping` | `GET`, `POST` | `public` | Liveness check confirming the HTTP listener is active. |
| `/$/ready`, `/$/ready/{ds}` | `GET` | `public` / `read` | Readiness check verifying datasets opened cleanly (returns `200` when ready). |
| `/$/health/primary`, `/$/health/read`, `/$/health/replica` | `GET` | `public` | Role-specific health probes for primary and replicated deployments. |
| `/$/server`, `/$/server/memory` | `GET`, `POST` | `any caller` / `metrics` | Server build metadata, dataset catalog summary, and memory breakdown. |
| `/$/metrics` | `GET` | `metrics` | Prometheus text metrics (and optional Fuseki metric names). |
| `/$/datasets` | `GET`, `POST` | `any caller` / `server-admin` | List accessible datasets or create a persistent or in-memory dataset. |
| `/$/datasets/{ds}` | `GET`, `POST`, `DELETE` | `read` / `admin` | Inspect dataset metadata, update configuration, or delete a dataset. |
| `/$/datasets/{ds}/clone`, `/$/datasets/{ds}/rename` | `POST` | `admin` / `server-admin` | Clone a dataset into an independent copy or rename a dataset. |
| `/$/stats`, `/$/stats/{ds}` | `GET`, `POST` | `any caller` / `read` | Fuseki-compatible server and per-dataset statistics. |
| `/$/compact/{ds}`, `/$/compaction/{ds}` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Trigger manual compaction or configure automatic compaction thresholds. |
| `/$/quota/{ds}` | `GET`, `PUT`, `DELETE` | `read` / `server-admin` | Inspect, override, or reset a persistent dataset's storage quota. |
| `/$/settings/{ds}`, `/$/settings/{ds}/{kind}`, `/$/server/settings/{kind}` | `GET`, `PUT`, `PATCH`, `DELETE` | `read` / `admin` / `server-admin` | Read, update, or reset layered dataset and server settings. |
| `/$/server/secrets`, `/$/server/secrets/{name}` | `GET`, `PUT`, `DELETE` | `server-admin` | List, seal, or delete runtime model secrets. |
| `/$/tasks`, `/$/tasks/{id}` | `GET`, `DELETE` | `any caller` | List, inspect, or cancel asynchronous background tasks. |
| `/$/views/{ds}`, `/$/views/{ds}/{name}`, `/$/views/{ds}/{name}/rebuild` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Manage and rebuild incremental views. |
| `/$/format`, `/$/lint` | `POST` | `any caller` | Format or lint SPARQL and RDF documents via the server engine. |

See [Server](../API.md#server) and [Datasets (admin)](../API.md#datasets-admin) for
metrics names, OpenTelemetry attributes, and task schemas. For worked verification steps
covering `/$/ready/{ds}`, graph and replication grants, and isolated backup restores
against a known query and commit, see [startup and shutdown](../operations/README.md#startup-and-shutdown),
[graph and triple protections](../server/README.md#graph-and-triple-protections), and
[test a restore](../operations/README.md#test-a-restore).

## Commits, branches, snapshots, and backups

Every committed write advances a gap-free commit sequence. History, branch, snapshot,
backup, and replication routes operate on these revisions.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/commits/{ds}`, `/$/commits/{ds}/{reference}`, `/$/commits/{ds}/timeline` | `GET` | `read` | List commits, inspect one commit by sequence or ref, or read timeline summaries. |
| `/{ds}/diff`, `/{ds}/history`, `/{ds}/changes`, `/{ds}/sparql/diff` | `GET`, `POST` | `read` | Compute quad diffs, query the change log, stream change feeds, or diff query results. |
| `/$/snapshots/{ds}`, `/$/snapshots/{ds}/{name}`, `/$/history/{ds}` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Create, list, or delete named snapshots and configure history retention. |
| `/$/branches/{ds}`, `/$/branches/{ds}/{name}` | `GET`, `POST`, `PATCH`, `DELETE` | `read` | List, create, update protection on, or delete branches (branch permissions enforced per action). |
| `/$/merge/{ds}`, `/$/cherry-pick/{ds}`, `/$/commit-graph/{ds}` | `GET`, `POST` | `read` | Preview or execute branch merges and cherry-picks, or inspect the commit DAG. |
| `/$/change-requests/{ds}`, `/$/change-requests/{ds}/{id}`, `/$/change-requests/{ds}/{id}/reviews`, `/$/change-requests/{ds}/{id}/merge` | `GET`, `POST`, `PATCH` | `read` / branch roles | Manage branch change requests, record reviews, and merge approved requests. |
| `/$/backup/{ds}`, `/$/backups-list` | `GET`, `POST` | `admin` / `any caller` | Write Fuseki-style N-Quads backup files and list generated dump files. |
| `/$/backups/{ds}`, `/$/backups/{ds}/{repo}/{backup}`, `/$/backups/{ds}/{repo}/{backup}/verify`, `/$/backups/{ds}/{repo}/{backup}/restore` | `GET`, `POST`, `DELETE` | `read` / `admin` | Create, list, inspect, verify, restore, or delete repository backups. |
| `/$/repositories`, `/$/repositories/{repo}`, `/$/repositories/{repo}/test`, `/$/repositories/{repo}/verify`, `/$/repositories/{repo}/gc`, `/$/repositories/{repo}/backups`, `/$/repositories/{repo}/locks` | `GET`, `PUT`, `POST`, `DELETE` | `any caller` / `server-admin` | Register, test, verify, garbage-collect, and inspect backup repositories and locks (including `DELETE /$/repositories/{repo}/locks/{id}`). |
| `/$/backup-policies`, `/$/backup-policies/preview`, `/$/backup-policies/{policy}`, `/$/backup-policies/{policy}/run`, `/$/backup-policies/{policy}/retention`, `/$/backup-policies/{policy}/runs` | `GET`, `PUT`, `POST`, `DELETE` | `server-admin` | Manage scheduled backup policies, schedule previews, retention runs, and manual executions. |
| `/$/replication/{ds}`, `/$/replication/{ds}/{action}` | `GET`, `POST` | `read` / `server-admin` | Inspect replication status or run `promote`, `demote`, `pause`, `resume`, `reseed`, and `follow`. |

See [Commits](../API.md#commits), [Branches and merges](../API.md#branches-and-merges),
[Point-in-time reads and snapshots](../API.md#point-in-time-reads-and-snapshots), and
[Backup repositories](../API.md#backup-repositories) for payload schemas and error codes.

## Search, vector, graph, and GeoSPARQL

Search and analytics routes manage auxiliary indexes and execute standalone or
hybrid retrieval outside SPARQL queries.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/text/{ds}`, `/$/text/{ds}/rebuild`, `/{ds}/text` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Configure or rebuild full-text BM25 indexes and run standalone text or entity search. |
| `/$/vector/{ds}`, `/$/vector/{ds}/{name}`, `/$/vector/{ds}/{name}/rebuild`, `/$/vector/{ds}/{name}/reembed`, `/$/vector/{ds}/{name}/recall`, `/$/vector/{ds}/{name}/projection` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Manage HNSW vector indexes, quantization settings, rebuilds, re-embedding, recall checks (`read`), and 2D projections (`read`). |
| `/$/geo/{ds}`, `/$/geo/{ds}/rebuild`, `/{ds}/geo`, `/$/geo/convert` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` / `any caller` | Configure or rebuild GeoSPARQL spatial indexes, query spatial bounds, or convert geometry formats. |
| `/$/algo/{ds}/projections`, `/$/algo/{ds}/projections/{name}`, `/$/algo/{ds}/run` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` / by operation | Manage named graph projections and run PageRank, community detection, centrality, similarity, or embeddings. |

Path search and hybrid text-vector ranking are also exposed through SPARQL property
functions and service clauses documented in [Full-text search](../API.md#full-text-search),
[Vector similarity](../API.md#vector-similarity), [Path search](../API.md#path-search),
[Graph algorithms](../API.md#graph-algorithms), and [GeoSPARQL](../API.md#geosparql).

## Reasoning, ontology, SHACL, and ShEx

These routes configure inference profiles, classify OWL 2 ontologies, explain derived
facts, and validate RDF against SHACL or ShEx schemas.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/reason/{ds}`, `/$/reason/{ds}/auto`, `/$/reason/{ds}/diagnostics` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Run materialization, configure automatic reasoning, or inspect derivation diagnostics. |
| `/$/reason/{ds}/explain`, `/$/reason/{ds}/justify`, `/$/reason/{ds}/diff` | `GET`, `POST` | `read` | Explain why a triple was derived or missing, compute minimal justifications, or diff entailments. |
| `/$/rdfs/{ds}`, `/$/reason/{ds}/query` | `GET`, `PUT`, `DELETE` | `read` / `admin` | Configure RDFS-on-read schemas or query-time demand reasoning. |
| `/$/ontology/{ds}`, `/$/ontology/{ds}/axioms`, `/$/ontology/{ds}/entities` | `GET`, `POST` | `read` / `write` | Inspect ontology summaries, axioms, entities, hierarchies, imports, and diffs. |
| `/$/ontology/{ds}/classify`, `/$/ontology/{ds}/classification`, `/$/ontology/{ds}/auto` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Run OWL 2 EL/Horn-SHIQ/DL classification, read kept classifications, or schedule automatic classification. |
| `/$/validation/{ds}` | `GET`, `PUT`, `DELETE` | `read` / `admin` | Configure or disable the dataset write-time SHACL or ShEx validation guard. |
| `/{ds}/shacl`, `/{ds}/shex` | `POST` | `read` | Run on-demand SHACL or ShEx validation against submitted shapes or schemas. |
| `/$/forms/{ds}`, `/$/forms/{ds}/check`, `/$/forms/{ds}/save` | `GET`, `POST` | `read` / branch `write` | Fetch SHACL-derived editing forms (`read`), validate form drafts, and apply form edits (branch `write` permission required for `/check` and `/save`). |

See [Ontology](../API.md#ontology), [Reasoning status and diagnostics](../API.md#reasoning-status-and-diagnostics),
[Write-time validation](../API.md#write-time-validation), [SHACL validation](../API.md#shacl-validation),
and [ShEx validation](../API.md#shex-validation).

## Authentication, RBAC, MCP, and Ask

Authentication routes handle browser sessions, OIDC sign-in, CLI device-flow tokens, and
personal API tokens. Agent routes expose MCP tools, natural-language Ask, and memory
workflows.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/auth/config`, `/$/whoami` | `GET` | `public` | Discover enabled sign-in methods and inspect the caller's principal and effective permissions. |
| `/$/auth/login`, `/$/auth/logout` | `POST` | `public` / `any caller` | Create or terminate a browser session. |
| `/$/auth/oidc/login`, `/$/auth/oidc/callback`, `/$/auth/oidc/backchannel-logout` | `GET`, `POST` | `public` | OIDC authorization code flow and back-channel logout. |
| `/$/auth/device`, `/$/auth/token`, `/$/auth/cli/authorize` | `POST` | `public` / `web session` | RFC 8628 device flow and browser-approved CLI token issuance. |
| `/$/auth/tokens`, `/$/auth/tokens/{id}` | `GET`, `POST`, `DELETE` | `signed in` / `server-admin` | Create, list, or revoke personal bearer tokens. |
| `/$/mcp` | `GET`, `POST`, `DELETE` | `any caller` | Streamable HTTP Model Context Protocol endpoint (JSON-RPC). |
| `/.well-known/oauth-protected-resource` | `GET` | `public` | OAuth protected-resource metadata for MCP clients. |
| `/{ds}/ask`, `/{ds}/sparql/explain` | `POST` | `read` | Run natural-language question answering or explain a SPARQL query with the configured model. |
| `/$/asks/{ds}`, `/$/asks/{ds}/{id}/feedback` | `GET`, `POST`, `DELETE` | `read` | List, clear, or submit feedback on recorded Ask sessions. |
| `/{ds}/recall`, `/{ds}/memory/brief`, `/$/memory/{ds}`, `/$/memory/{ds}/inbox` | `GET`, `POST` | `read` | Recall grounded agent memory (`POST`), generate session briefs (`POST`), read memory status (`GET /$/memory/{ds}`; configure through `/$/settings/{ds}/memory`), and inspect the review inbox (`GET /$/memory/{ds}/inbox`). |

See [Authentication and access control](../API.md#authentication-and-access-control),
[MCP server](../API.md#mcp-server), and [Natural-language questions](../API.md#natural-language-questions).

## Error envelope and status codes

Most non-2xx HTTP error responses return a JSON object containing at least `error` and
`requestId`, where `requestId` matches the `X-Request-Id` response header for log
correlation. Redirects (`302`, `303`), `304 Not Modified` and `HEAD` responses carry no
JSON error body, `422` validation rejections return `text/turtle` when `Accept: text/turtle`
is sent, and protocol-specific routes such as `/{ds}/graphql` and `/$/mcp` use GraphQL
`errors` and JSON-RPC error payloads:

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
| `400` | Parse error, invalid parameter, or nesting limit exceeded (`256` brackets, `1024` algebra levels, `4000` plan levels, `256` triple-term depth). | Includes `line` and `column` when available. |
| `401`, `403` | Missing/invalid credentials (`401`) or insufficient dataset, graph, branch, or server permission (`403`). | `403` also returned for refused cross-origin browser writes on open servers. |
| `404` | Unknown dataset, route, snapshot, commit, or resource. | |
| `405` | Unsupported HTTP method, such as an update sent with `GET`. | |
| `408` | Query, update, or format request exceeded its timeout. | |
| `409` | Conflict with current state, such as a duplicate name, locked setting, or declared dataset deletion. | `locked-by-config`, `declared-dataset`. |
| `410` | Requested commit existed but its historical data is no longer retained. | `history-gone`. |
| `412` | Failed `If-Match` or `If-None-Match` precondition, or RDF Patch `prev` mismatch. | `precondition-failed`, `prev-mismatch`. |
| `413` | Request body or decompressed RDF source exceeded its configured limit. | |
| `415` | Unsupported `Content-Type` or `Content-Encoding`. | |
| `421` | Unrecognized `Host` header on a server without authentication. | |
| `422` | Write-time SHACL/ShEx validation rejection, reasoning budget overflow, or unformattable input. | `reasoning-budget`, `reasoning-rules`. |
| `429` | Request exceeded a configured per-client rate limit. | Includes `Retry-After` and `RateLimit` headers. |
| `501` | Feature omitted from the current build or unsupported on the target dataset. | |
| `503` | Cancelled query, concurrency cap reached, failed WAL write (writes blocked until restart), or dataset restore in progress. | `dataset-restoring` with `Retry-After: 5`; query admission returns `Retry-After: 1`. |
| `507` | Query memory/row/result/outbound budget exceeded, dataset quota exceeded, or insufficient free disk space. | Body names the exceeded budget (for example `outbound-bytes`). |
| `500` | Unexpected internal error. | |

For full nesting-limit rules and backup-specific error codes, see
[Errors](../API.md#errors).
