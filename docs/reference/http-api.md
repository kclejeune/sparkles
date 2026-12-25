---
description: Domain-indexed reference for the Sparkles HTTP API, covering Fuseki-compatible SPARQL and Graph Store endpoints, admin routes, error contracts, and OpenAPI 3.1.
---

# HTTP API reference

Sparkles serves Fuseki-compatible SPARQL 1.1 and Graph Store routes under `/{ds}` plus
admin, versioning, search, reasoning and agent extensions under `/$/`. Dataset names match
`[A-Za-z0-9_.-]+`, and JSON routes use `application/json`. Without `--auth-config`,
routes stay open subject to host and origin checks; with auth enabled, every route
enforces the listed permission unless `anonymous` holds a grant. Full payloads and
pagination live in [API.md](../API.md) and OpenAPI 3.1.

## OpenAPI 3.1 specification

| Interface | Format | Access | Notes |
|---|---|---|---|
| `GET /$/openapi.json` | JSON | `public` | Carries `ETag`; supports `If-None-Match` (`304`). |
| `GET /$/openapi.yaml` | YAML | `public` | Same spec serialized as YAML with `ETag`. |
| `sparkles openapi [--format yaml]` | JSON or YAML | Local CLI | Emits spec without starting a server. |

Operations include `operationId`, `tags`, `x-sparkles-permission` and
`x-sparkles-pagination`. Permission values are `public`, `any caller`, `signed in`,
`web session`, dataset roles (`read`, `write`, `admin`) and server roles (`metrics`,
`federate`, `server-admin`).

## Fuseki-compatible SPARQL and Graph Store

Queries accept `at=`, `timeout=` (up to `--max-timeout`), `execution=auto|streaming` and
budget caps (`memory-mb`, `spill-mb`, `max-rows`, `max-rows-produced`, `max-result-mb`).
Conditional writes honor `If-Match` and `If-None-Match`.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/{ds}/sparql`, `/{ds}/query` | `GET`, `POST` | `read` | SPARQL SELECT, ASK, CONSTRUCT or DESCRIBE. |
| `/{ds}/update` | `POST` | `write` | SPARQL Update; supports `dryRun=true` (`Sparkles-Dry-Run: true`) and commit messages. |
| `/{ds}/data` | `GET`, `HEAD`, `PUT`, `POST`, `DELETE` | `read` / `write` | Graph Store Protocol (`?default`, `?graph=IRI`). |
| `/{ds}/get` | `GET`, `HEAD` | `read` | Read-only Graph Store alias. |
| `/{ds}/{graph}` | `GET`, `HEAD`, `PUT`, `POST`, `DELETE` | `read` / `write` | Direct naming when `--gsp-direct-naming` is set. |
| `/{ds}` | `GET`, `HEAD`, `POST`, `PUT`, `DELETE` | by operation | Multiplexed Fuseki endpoint. |
| `/{ds}/patch` | `POST`, `PATCH` | `write` | RDF Patch transaction with optional `prev` check. |
| `/{ds}/upload` | `POST` | `write` | Bulk RDF, CSV or TSV upload with mapping params. |
| `/{ds}/explain` | `GET`, `POST` | `read` | Logical and physical query plan (with optional stats). |
| `/{ds}/queries/{name}` | `GET`, `POST` | `read` | Stored parameterized SPARQL query. |
| `/{ds}/graphql`, `/{ds}/graphql/schema` | `GET`, `POST` | `read` (mutations: `write`) | GraphQL query, mutation or schema. |
| `/{ds}/cypher` | `GET`, `POST` | `read` | Read-only openCypher query. Settings are at `/$/cypher/{ds}`. |
| `/{ds}/live` | `GET` | `read` | Stream incremental live-query or view updates. |
| `/{ds}/prefixes` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `write` | Manage namespace prefixes. |

See [SPARQL protocol](../API.md#per-dataset-sparql-protocol-fuseki-compatible),
[stored queries](../API.md#stored-queries),
[incremental views](../API.md#incremental-views), [GraphQL](../API.md#graphql) and
[Cypher](../API.md#cypher) for
media types, parameters and response bodies.

## Server health, admin, and dataset lifecycle

Long-running routes return a task ID tracked under `/$/tasks`.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/ping` | `GET`, `POST` | `public` | Liveness probe for active HTTP listener. |
| `/$/ready`, `/$/ready/{ds}` | `GET` | `public` / `read` | Readiness probe (`200` when ready). |
| `/$/health/primary`, `/$/health/read`, `/$/health/replica` | `GET` | `public` | Role-specific health probes. |
| `/$/server`, `/$/server/memory` | `GET`, `POST` | `any caller` / `metrics` | Build metadata, catalog summary and memory report. |
| `/$/metrics` | `GET` | `metrics` | Prometheus text metrics (optional Fuseki names). |
| `/$/datasets` | `GET`, `POST` | `any caller` / `server-admin` | List or create datasets. |
| `/$/datasets/{ds}` | `GET`, `POST`, `DELETE` | `read` / `admin` | Inspect, configure or delete a dataset. |
| `/$/datasets/{ds}/clone`, `/$/datasets/{ds}/rename` | `POST` | `admin` / `server-admin` | Clone or rename a dataset. |
| `/$/stats`, `/$/stats/{ds}` | `GET`, `POST` | `any caller` / `read` | Fuseki-compatible server and dataset stats. |
| `/$/compact/{ds}`, `/$/compaction/{ds}` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Trigger compaction or set auto-compaction thresholds. |
| `/$/tiering/{ds}` | `GET` | `read` | Segment tier status of a dataset or branch. |
| `/$/quota/{ds}` | `GET`, `PUT`, `DELETE` | `read` / `server-admin` | Inspect, override or reset storage quota. |
| `/$/settings/{ds}`, `/$/settings/{ds}/{kind}`, `/$/server/settings/{kind}` | `GET`, `PUT`, `PATCH`, `DELETE` | `read` / `admin` / `server-admin` | Manage layered dataset and server settings. |
| `/$/server/secrets`, `/$/server/secrets/{name}` | `GET`, `PUT`, `DELETE` | `server-admin` | List, seal or delete runtime model secrets. |
| `/$/running`, `/$/running/{id}` | `GET`, `DELETE` | `any caller` | List running queries with their live progress, or cancel one. |
| `/$/tasks`, `/$/tasks/{id}` | `GET`, `DELETE` | `any caller` | List, inspect or cancel background tasks. |
| `/$/running`, `/$/running/{id}` | `GET`, `DELETE` | `any caller` | List running queries, follow [the progress](../API.md#live-query-progress) of one, or cancel it. |
| `/$/views/{ds}`, `/$/views/{ds}/{name}`, `/$/views/{ds}/{name}/rebuild` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Manage and rebuild incremental views. |
| `/$/view-graphs/{ds}`, `/$/view-graphs/{ds}/declassify` | `GET`, `POST` | `admin` | List the output graphs of views and declassify one. |
| `/$/format`, `/$/lint` | `POST` | `any caller` | Format or lint SPARQL and RDF documents. |

See [server](../API.md#server) and [datasets admin](../API.md#datasets-admin) for
metrics, task schemas and configuration details. Verify operational checks in
[startup and shutdown](../operations/README.md#startup-and-shutdown),
[access control](../server/README.md#graph-and-triple-protections) and
[test a restore](../operations/README.md#test-a-restore).

## Commits, branches, snapshots, and backups

Every committed write advances a gap-free commit sequence.

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/commits/{ds}`, `/$/commits/{ds}/{reference}`, `/$/commits/{ds}/timeline` | `GET` | `read` | List commits, inspect one ref or read timelines. |
| `/{ds}/diff`, `/{ds}/history`, `/{ds}/changes`, `/{ds}/sparql/diff` | `GET`, `POST` | `read` | Quad diffs, change log, change feeds or result diffs. |
| `/$/snapshots/{ds}`, `/$/snapshots/{ds}/{name}`, `/$/history/{ds}` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Named snapshots and history retention. |
| `/$/branches/{ds}`, `/$/branches/{ds}/{name}` | `GET`, `POST`, `PATCH`, `DELETE` | `read` | Manage branches and protection (per-action roles). |
| `/$/merge/{ds}`, `/$/cherry-pick/{ds}`, `/$/commit-graph/{ds}` | `GET`, `POST` | `read` | Preview/run merges, cherry-picks or inspect DAG. |
| `/$/change-requests/{ds}`, `/$/change-requests/{ds}/{id}`, `/$/change-requests/{ds}/{id}/reviews`, `/$/change-requests/{ds}/{id}/merge` | `GET`, `POST`, `PATCH` | `read` / branch roles | Change requests, reviews and approved merges. |
| `/$/backup/{ds}`, `/$/backups-list` | `GET`, `POST` | `admin` / `any caller` | Fuseki-style N-Quads dumps and dump listings. |
| `/$/backups/{ds}`, `/$/backups/{ds}/{repo}/{backup}`, `/$/backups/{ds}/{repo}/{backup}/verify`, `/$/backups/{ds}/{repo}/{backup}/restore` | `GET`, `POST`, `DELETE` | `read` / `admin` | Repository backup lifecycle. |
| `/$/repositories`, `/$/repositories/{repo}`, `/$/repositories/{repo}/test`, `/$/repositories/{repo}/verify`, `/$/repositories/{repo}/gc`, `/$/repositories/{repo}/backups`, `/$/repositories/{repo}/locks` | `GET`, `PUT`, `POST`, `DELETE` | `any caller` / `server-admin` | Backup repos, checks, GC and locks (`DELETE /$/repositories/{repo}/locks/{id}`). |
| `/$/backup-policies`, `/$/backup-policies/preview`, `/$/backup-policies/{policy}`, `/$/backup-policies/{policy}/run`, `/$/backup-policies/{policy}/retention`, `/$/backup-policies/{policy}/runs` | `GET`, `PUT`, `POST`, `DELETE` | `server-admin` | Scheduled backup policies, previews and retention. |
| `/$/replication/{ds}`, `/$/replication/{ds}/{action}` | `GET`, `POST` | `read` / `server-admin` | Status or `promote`, `demote`, `pause`, `resume`, `reseed`, `follow`. |

See [commits](../API.md#commits), [branches and merges](../API.md#branches-and-merges),
[snapshots](../API.md#point-in-time-reads-and-snapshots) and
[backup repositories](../API.md#backup-repositories) for payloads and error codes.

## Search, vector, graph, and GeoSPARQL

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/text/{ds}`, `/$/text/{ds}/rebuild`, `/{ds}/text` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | BM25 full-text indexes, rebuilds and search. |
| `/$/vector/{ds}`, `/$/vector/{ds}/{name}`, `/$/vector/{ds}/{name}/rebuild`, `/$/vector/{ds}/{name}/reembed`, `/$/vector/{ds}/{name}/recall`, `/$/vector/{ds}/{name}/projection`, `/$/vector-projections/{ds}` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | HNSW indexes, quantization, recall and 2D projections (`read`). |
| `/$/geo/{ds}`, `/$/geo/{ds}/rebuild`, `/{ds}/geo`, `/$/geo/convert` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` / `any caller` | Spatial indexes, bounds queries and geometry conversion. |
| `/$/algo/{ds}/projections`, `/$/algo/{ds}/projections/{name}`, `/$/algo/{ds}/run`, `/$/algo/{ds}/export` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` / by operation | Named projections, graph algorithms and Arrow export of projections (`read`). |

SPARQL bindings are documented in [full-text](../API.md#full-text-search),
[vector](../API.md#vector-similarity), [paths](../API.md#path-search),
[graph algorithms](../API.md#graph-algorithms) and [GeoSPARQL](../API.md#geosparql).

## Reasoning, ontology, SHACL, and ShEx

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/reason/{ds}`, `/$/reason/{ds}/auto`, `/$/reason/{ds}/diagnostics` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | Materialization, auto-reasoning and diagnostics. |
| `/$/reason/{ds}/explain`, `/$/reason/{ds}/justify`, `/$/reason/{ds}/diff` | `GET`, `POST` | `read` | Explanations, minimal justifications and entailment diffs. |
| `/$/rdfs/{ds}`, `/$/reason/{ds}/query` | `GET`, `PUT`, `DELETE` | `read` / `admin` | RDFS-on-read and query-time demand reasoning. |
| `/$/ontology/{ds}`, `/$/ontology/{ds}/axioms`, `/$/ontology/{ds}/entities` | `GET`, `POST` | `read` / `write` | Summaries, axioms, entities, hierarchies, imports, diffs. |
| `/$/ontology/{ds}/classify`, `/$/ontology/{ds}/classification`, `/$/ontology/{ds}/auto` | `GET`, `PUT`, `POST`, `DELETE` | `read` / `admin` | EL/Horn-SHIQ/DL classification, kept reads and auto runs. |
| `/$/validation/{ds}` | `GET`, `PUT`, `DELETE` | `read` / `admin` | Write-time SHACL/ShEx guard configuration. |
| `/{ds}/shacl`, `/{ds}/shex` | `POST` | `read` | On-demand SHACL or ShEx validation. |
| `/$/forms/{ds}`, `/$/forms/{ds}/check`, `/$/forms/{ds}/save` | `GET`, `POST` | `read` / branch `write` | SHACL editing forms (`read`), draft checks and saves. |

See [ontology](../API.md#ontology),
[reasoning](../API.md#reasoning-status-and-diagnostics),
[write-time validation](../API.md#write-time-validation),
[SHACL](../API.md#shacl-validation) and [ShEx](../API.md#shex-validation) for payload
details.

## Authentication, RBAC, MCP, and Ask

| Route | Methods | Permission | Purpose |
|---|---|---|---|
| `/$/auth/config`, `/$/whoami` | `GET` | `public` | Sign-in methods and caller permissions. |
| `/$/auth/login`, `/$/auth/logout` | `POST` | `public` / `any caller` | Start or end a browser session. |
| `/$/auth/oidc/login`, `/$/auth/oidc/callback`, `/$/auth/oidc/backchannel-logout`, `/$/auth/oidc/frontchannel-logout` | `GET`, `POST` | `public` | OIDC authorization code flow and logout. |
| `/$/auth/device`, `/$/auth/token`, `/$/auth/cli/authorize` | `POST` | `public` / `web session` | RFC 8628 device flow and CLI tokens. |
| `/$/auth/tokens`, `/$/auth/tokens/{id}` | `GET`, `POST`, `DELETE` | `signed in` / `server-admin` | Create, list or revoke personal bearer tokens. |
| `/$/mcp` | `GET`, `POST`, `DELETE` | `any caller` | Streamable HTTP MCP endpoint (JSON-RPC). |
| `/.well-known/oauth-protected-resource` | `GET` | `public` | OAuth protected-resource metadata for MCP. |
| `/{ds}/ask`, `/{ds}/sparql/explain` | `POST` | `read` | Natural-language QA or model-generated query explanation. |
| `/$/asks/{ds}`, `/$/asks/{ds}/{id}/feedback` | `GET`, `POST`, `DELETE` | `read` | List, clear or rate Ask sessions. |
| `/{ds}/recall`, `/{ds}/memory/brief`, `/$/memory/{ds}`, `/$/memory/{ds}/inbox` | `GET`, `POST` | `read` | Memory recall (`POST`), brief (`POST`), status (`GET`) and inbox (`GET`). |

Configure memory through `/$/settings/{ds}/memory`. See
[authentication](../API.md#authentication-and-access-control),
[MCP server](../API.md#mcp-server) and
[Ask](../API.md#natural-language-questions) for protocol contracts.

## Error envelope and status codes

Non-2xx responses normally return JSON with `error` and `requestId` (matching
`X-Request-Id`). Redirects (`302`, `303`), `304` and `HEAD` carry no error body; `422`
returns `text/turtle` when `Accept: text/turtle` is sent; `/{ds}/graphql` and `/$/mcp`
use GraphQL `errors` and JSON-RPC error envelopes:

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
| `400` | Parse error, invalid param or nesting cap (`256` brackets, `1024` algebra, `4000` plan, `256` triple-term). | Includes `line` and `column` when available. |
| `401`, `403` | Bad/missing credentials (`401`) or insufficient permission (`403`). | `403` also for refused open-server CORS writes. |
| `404` | Unknown dataset, route, snapshot, commit or resource. | |
| `405` | Unsupported HTTP method. | |
| `408` | Query, update or format timeout. | |
| `409` | Conflict: duplicate name, locked setting or declared dataset delete. | `locked-by-config`, `declared-dataset`. |
| `410` | Commit existed but historical data expired. | `history-gone`. |
| `412` | Failed `If-Match`/`If-None-Match` or RDF Patch `prev`. | `precondition-failed`, `prev-mismatch`. |
| `413` | Request body or decompressed input over limit. | |
| `415` | Unsupported `Content-Type` or `Content-Encoding`. | |
| `421` | Unrecognized `Host` on unauthenticated server. | |
| `422` | SHACL/ShEx guard rejection, reasoning overflow or unformattable input. | `reasoning-budget`, `reasoning-rules`. |
| `429` | Per-client rate limit exceeded. | `Retry-After`, `RateLimit`. |
| `501` | Feature omitted from build or unsupported on dataset. | |
| `503` | Cancelled, concurrency cap, failed WAL write (writes blocked until restart) or restore active. | `dataset-restoring` (`Retry-After: 5`); admission (`Retry-After: 1`). |
| `507` | Query budget, dataset quota or free-disk limit exceeded. | Body names budget (for example `outbound-bytes`). |
| `500` | Unexpected internal error. | |

Full nesting limits and backup codes live in [Errors](../API.md#errors).
