---
description: Incremental Z-set materialized views, named graph views, SSE and WebSocket live queries, maintained property paths, ordered windows, and provenance witnesses.
---

# Incremental views and live queries

Polling expensive SPARQL queries wastes CPU and misses intermediate edits. Sparkles compiles `SELECT` and `CONSTRUCT` views into incremental Z-set circuits that update only when matching triples change and push live diffs over Server-Sent Events (SSE) and WebSockets.

```mermaid
flowchart TD
    commit["Commit changes"] --> filter["Affected pattern filter"]
    filter -->|"unrelated"| skip["Skip pass"]
    filter -->|"matching"| circuit["Z-set and path circuit"]
    circuit --> state["Versioned table or window"]
    state --> read["SERVICE view:read"]
    state -->|"mode: graph"| graph["Named graph commit"]
    state --> live["SSE and WebSocket live deltas"]
```

## Materialized views

Manage named views, rebuild suspended circuits, inspect view-graph marks, and open live subscriptions through the server API:

```http
GET|PUT|DELETE /api/v1/datasets/{dataset}/views/{name}
POST           /api/v1/datasets/{dataset}/views/{name}/rebuild
GET            /api/v1/datasets/{dataset}/view-graphs
POST           /api/v1/datasets/{dataset}/view-graphs/declassify
GET            /api/v1/datasets/{dataset}/live
GET            /api/v1/datasets/{dataset}/live/ws
```

Define a materialized view over a running dataset:

```sh
curl -X PUT http://localhost:3030/api/v1/datasets/org/views/active-teams \
  -H 'content-type: application/json' \
  -d '{"query":"SELECT ?team ?lead WHERE { ?team <urn:lead> ?lead }","branches":["main"]}'
```

Sparkles compiles basic graph patterns, named graphs, filters, bindings, unions, optionals, negation, subqueries, grouping, ordered aggregates, ordered windows, and `+` or `*` property paths into Z-set circuits. Unsupported subtrees fall back to exact recomputation, while features without a value per snapshot are rejected outright. Unrelated commits skip maintenance, and identical queries under matching grants share one circuit.

### Querying views in SPARQL

Query a maintained table view directly inside SPARQL via `SERVICE view:read`, or inspect a 100-row live preview from the **Views** panel on `/ui/datasets/{name}`:

```sparql
PREFIX view: <urn:x-sparkles:view#>
SELECT ?team ?lead WHERE {
  SERVICE view:read {
    [] view:name "active-teams" ; view:bind ?team, ?lead .
  }
}
```

### Commit-time and graph views

By default, views update asynchronously on a shared worker pool (`--view-threads`). Views also support commit-time updates and derived named graphs:

- **Commit-time maintenance:** setting `"maintenance": "commit"` on a fully incremental table view exposes updates immediately on commit. Adding `"onFailure": "reject"` rejects writes that exceed the view budget with HTTP 409 instead of suspending the view.
- **Graph views:** setting `"mode": "graph"` on a CONSTRUCT view writes net changes into a reserved named graph (default `urn:x-sparkles:view:{name}`), making them visible to triple patterns, Graph Store reads, and exports. When a policy restricts dataset reads, administrators must set `"declassify": true` when defining a graph view or creation fails with HTTP 403 (`declassify-required`), and the definition is recorded in the audit log.

## SSE and WebSocket live queries

Applications subscribing to live changes connect to the live SSE route or upgrade the WebSocket route to multiplex multiple client-named subscriptions on one socket. Send a JSON subscription frame with an optional `coalesceMs` batch window or `after` resume token:

```json
{"id":"teams","query":"SELECT ?team WHERE { ?team a <urn:Team> }","coalesceMs":50}
```

Streams deliver an initial snapshot pinned to a commit, followed by incremental row diffs (with row `position` for ordered queries). A diff above one page triggers an atomic reset; one page holds 10,000 rows or 1 MiB, or one wide row up to 8 MiB.

Clients discard partial pages on disconnect and resume from the last completed `Last-Event-ID` or `resume` token. Subscriptions bind to the authorized branch name and UUID, so renaming a branch closes active streams.

## Provenance witnesses

Named views accept none, count, lineage, or `why` provenance modes so callers can trace why a row appears in a view result. Query retained table witnesses through `SERVICE view:read`, or query ground triple support for `CONSTRUCT` views through `SERVICE view:why`:

```sparql
PREFIX view: <urn:x-sparkles:view#>
SELECT ?team ?w ?triple ?graph WHERE {
  SERVICE view:read {
    [] view:name "active-teams" ; view:bind ?team ;
       view:witness ?w ; view:support ?triple ; view:supportGraph ?graph .
  }
}
```

Ad hoc unordered incremental `SELECT` queries also accept `?provenance=why` on the SPARQL query endpoint using a private, request-scoped circuit. Reading witnesses requires read access to the underlying data, not only the view grant.

## Tradeoffs and limits

- **Commit-time views:** enabling a commit-time view disables group commit on that dataset while the view exists, and commit-time graph views are unsupported.
- **Clones and restores:** backups and clones restore views in a suspended state (reason `cloned` on local clones) until explicitly resumed or rebuilt.
- **Budgets and timeouts:** views enforce per-view `memoryBytes` limits; exceeding memory or timing out on three consecutive commits suspends the view without altering dataset writes.
- **Replication with marked graphs:** primaries refuse to replicate a dataset that holds an undeclassified view graph mark.

## Reference

- **HTTP routes and JSON schemas:** [HTTP and protocol API](../reference/http-api.md) documents view definitions, graph declassification, SSE/WebSocket framing, and provenance parameters.
- **Browser previews:** [Datasets, branches, and admin](ui-datasets-and-admin.md) covers managing views in `/ui/`.
- **Internals and caps:** [Query planner and executor](../reference/architecture/query-engine.md) explains Z-set maintenance; [Limits and tradeoffs](../reference/limits.md) lists subscription and circuit caps.
