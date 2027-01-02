---
description: Route-indexed reference for the Sparkles HTTP and protocol API, covering SPARQL, Graph Store, admin, versioning, reasoning, search, MCP, and error status codes.
---

# HTTP and protocol API

Sparkles serves its native HTTP API under `/api/v1`. Dataset resources start at
`/api/v1/datasets/{ds}`, where `{ds}` is the dataset name. Server administration
uses `/api/v1/server`. Fuseki compatibility endpoints retain their protocol paths
under `/{ds}` and `/$/`. The [OpenAPI document](../openapi.json) lists every method,
path, permission and payload schema. [API.md](../API.md) describes the protocols.

## OpenAPI 3.1 description

The server publishes `GET /api/v1/openapi.json` and `GET /api/v1/openapi.yaml`.
`sparkles tools openapi --format yaml` prints the specification offline. Each
operation has an `operationId`. The `x-sparkles-permission` and `x-sparkles-pagination`
extensions describe access and paging. The following sections list common requests.

## SPARQL, Graph Store, GraphQL, and Cypher

Queries accept a branch or historical revision. Conditional writes honor `If-Match`
and `If-None-Match`. A supported write accepts `dryRun=true` or the
`Sparkles-Dry-Run: true` header. A stored query definition belongs to the dataset.

```http
GET|POST /api/v1/datasets/{ds}/sparql
POST /api/v1/datasets/{ds}/update
DELETE|GET|HEAD|POST|PUT /api/v1/datasets/{ds}/data
PATCH|POST /api/v1/datasets/{ds}/patch
POST /api/v1/datasets/{ds}/upload
DELETE|GET|POST|PUT /api/v1/datasets/{ds}/prefixes
GET /api/v1/datasets/{ds}/stored-queries
DELETE|GET|PUT /api/v1/datasets/{ds}/stored-queries/{name}
GET /api/v1/datasets/{ds}/mappings
GET|POST /api/v1/datasets/{ds}/graphql
GET /api/v1/datasets/{ds}/graphql/schema
GET|POST /api/v1/datasets/{ds}/cypher
GET /api/v1/datasets/{ds}/live
GET /api/v1/datasets/{ds}/live/ws
```

Fuseki clients can also use the following dataset bindings.

```http
DELETE|GET|HEAD|POST|PUT /{ds}
DELETE|GET|HEAD|POST|PUT /{ds}/data
GET|HEAD /{ds}/get
PATCH|POST /{ds}/patch
DELETE|GET|POST|PUT /{ds}/prefixes
GET|POST /{ds}/query
POST /{ds}/shacl
GET|POST /{ds}/sparql
POST /{ds}/update
POST /{ds}/upload
DELETE|GET|HEAD|POST|PUT /{ds}/{graph}
```

## Server health, administration, and dataset lifecycle

Liveness checks the process. Readiness checks whether the server can accept requests.
A dataset PATCH renames a dataset or changes availability. Settings use a kind in
the resource path. GET reads the current value, PUT replaces it, PATCH changes fields
and DELETE resets the runtime layer.

```http
GET /api/v1/server
GET /api/v1/server/live
GET /api/v1/server/ready
GET /api/v1/server/metrics
GET /api/v1/server/queries
GET /api/v1/server/tasks
GET /api/v1/server/settings
DELETE|GET|PATCH|PUT /api/v1/server/settings/{kind}
GET|POST /api/v1/datasets
DELETE|GET|PATCH /api/v1/datasets/{ds}
GET /api/v1/datasets/{ds}/ready
GET /api/v1/datasets/{ds}/stats
POST /api/v1/datasets/{ds}/compact
GET /api/v1/datasets/{ds}/settings
DELETE|GET|PATCH|PUT /api/v1/datasets/{ds}/settings/{kind}
GET /api/v1/datasets/{ds}/settings/history
```

## Versioning, history, and backups

Commits, changes and snapshots belong to one dataset. The merge, revert and cherry-pick
operations use the same path for previews and writes. Backup policies and repositories
belong to the server.

```http
GET /api/v1/datasets/{ds}/commits
GET /api/v1/datasets/{ds}/changes
GET /api/v1/datasets/{ds}/diff
GET|PATCH|POST /api/v1/datasets/{ds}/branches
GET|POST /api/v1/datasets/{ds}/snapshots
POST /api/v1/datasets/{ds}/merge
POST /api/v1/datasets/{ds}/revert
POST /api/v1/datasets/{ds}/cherry-pick
GET /api/v1/datasets/{ds}/archive
POST /api/v1/datasets/{ds}/clone
GET|POST /api/v1/datasets/{ds}/backups
POST /api/v1/datasets/{ds}/dumps
GET /api/v1/datasets/{ds}/replication
POST /api/v1/server/backups
GET|POST /api/v1/server/backups/policies
GET|POST /api/v1/server/backups/repositories
```

## Search, vector, spatial, and graph algorithms

Index resources describe the dataset's indexes. Search operations read them.
Algorithm runs and projections operate on a selected graph.

```http
DELETE|GET|PUT /api/v1/datasets/{ds}/indexes/text
GET|POST /api/v1/datasets/{ds}/search/text
DELETE|GET|PUT /api/v1/datasets/{ds}/indexes/geo
GET /api/v1/datasets/{ds}/search/geo
GET /api/v1/datasets/{ds}/indexes/vector
POST /api/v1/datasets/{ds}/algorithms/runs
GET /api/v1/datasets/{ds}/algorithms/projections
POST /api/v1/datasets/{ds}/algorithms/export
```

## Reasoning, ontologies, validation, and forms

Reasoning and schema resources describe the dataset. Validation requests check data
against the supplied shapes or schema. Form checks and saves use distinct requests.

```http
GET /api/v1/datasets/{ds}/schema
GET /api/v1/datasets/{ds}/ontology
POST /api/v1/datasets/{ds}/ontology/check
DELETE|GET|POST /api/v1/datasets/{ds}/reasoning
POST /api/v1/datasets/{ds}/reasoning/explain
POST /api/v1/datasets/{ds}/validation/shacl
POST /api/v1/datasets/{ds}/validation/shex
GET|POST /api/v1/datasets/{ds}/validation/results
GET /api/v1/datasets/{ds}/forms
POST /api/v1/datasets/{ds}/forms/check
POST /api/v1/datasets/{ds}/forms/save
```

## Resource catalog and linked-data publishing

The server catalog manages sources, resources and grants. Published linked data uses
the `/ld` paths. The ontology search interface uses the OLS4 protocol.

```http
GET /api/v1/server/catalog/sources
GET /api/v1/server/catalog/registries
POST /api/v1/server/catalog/sources/harvest
POST /api/v1/server/catalog/resources/{id}/versions/{version}/pin
GET|POST /api/v1/server/catalog/resources
GET|PUT /api/v1/server/catalog/grants
POST /api/v1/datasets/{ds}/catalog/load
GET /ld
GET /ld/doc
GET /ld/search
GET /ols4/api
GET /ols4/api/ontologies
GET /ols4/api/search
```

## Authentication, MCP, Ask, memory, and jobs

Authentication and token management use `/api/v1/auth`. MCP uses its own transport at
`/mcp`. Ask sessions, memory, GraphRAG and jobs are scoped to a dataset.

```http
POST /api/v1/auth/login
POST /api/v1/auth/logout
GET /api/v1/auth/me
DELETE|GET|POST /api/v1/auth/tokens
DELETE|GET|POST /mcp
GET /.well-known/oauth-protected-resource
GET /api/v1/server/models
DELETE|GET|POST /api/v1/datasets/{ds}/ai/asks
GET /api/v1/datasets/{ds}/ai/graphrag
POST /api/v1/datasets/{ds}/memory/recall
POST /api/v1/datasets/{ds}/memory/brief
GET|POST /api/v1/datasets/{ds}/jobs
GET|POST /api/v1/server/watches
GET /api/v1/server/notifications
```

## Error envelope and status codes

Non-2xx HTTP responses return JSON with `error` and `requestId` (matching the `X-Request-Id`
response header). Redirects (`302`, `303`), `304`, and `HEAD` carry no body. Validation
rejections (`422`) return `text/turtle` when the request sends `Accept: text/turtle`.
GraphQL (`/api/v1/datasets/{ds}/graphql`) and MCP (`/mcp`) use GraphQL `errors` and JSON-RPC error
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
| `409` | A duplicate name, locked setting, or deletion of a declared dataset caused a conflict. | `locked-by-config`, `declared-dataset`. |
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
