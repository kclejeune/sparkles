---
description: Incremental materialized views (IVM), SSE live queries, maintained property paths, ordered windows, access grants, memory budgets, and provenance circuits.
---

# Incremental views and live queries

Sparkles maintains incremental materialized table views and Server-Sent Events (SSE) live queries across commits so repeated queries and subscribers receive updates without re-scanning the dataset ([API.md](../API.md#incremental-views), [F13](../specs/F13-incremental-views-and-provenance.md)). Return to the [Querying overview](README.md) for general SPARQL execution.

```mermaid
flowchart TD
    commit["Commit Net Changes"] --> filter["Affected Pattern Filter"]
    filter -->|"unrelated commit"| skip["Skip View Pass"]
    filter -->|"matching predicates"| circuit["Z-Set and Path Fixpoint Circuit"]
    circuit --> state["Versioned Table or Ordered Window"]
    state -->|"checkpoint and recovery"| log["Change Log and View State"]
    state --> read["SERVICE view:read"]
    state --> sse["GET /{ds}/live SSE Diffs"]
```

## Maintained table views and SSE live queries

A view compiles `SELECT` or `CONSTRUCT` into a Z-set operator circuit covering BGPs, `GRAPH`, `FILTER`, `BIND`, `UNION`, `OPTIONAL`, `MINUS`, `EXISTS`, `VALUES`, `DISTINCT`, subqueries, `GROUP BY`, `HAVING`, and supported property paths. Operators outside the incremental subset fall back to whole-query `recompute` nodes while preserving exact multiset semantics.

| Capability | Behavior and interfaces |
|---|---|
| Change filtering and sharing | Commits touching none of a view's patterns skip the view pass. Identical queries under identical caller access share one circuit, and view state checkpoints and recovers from the change log. |
| Aggregate maintenance | `MIN`, `MAX`, `GROUP_CONCAT`, and `SAMPLE` store per-group values in an ordered multiset (16 bytes per distinct value) so `GROUP_CONCAT` follows `ORDER BY` order and `SAMPLE` stays stable while its value remains present. |
| Live streams and client surfaces | Exposed through `GET /{ds}/live` (with `Last-Event-ID` resume), `SERVICE view:read`, Rust `Dataset::views` and `Dataset::live`, CLI `sparkles views` and `sparkles query --live`, and Python `Dataset.views` and `Dataset.live`. |
| Inference interaction | On datasets with RDFS on read or materialized inferences in the default graph, views switch automatically to whole-query `recompute` on relevant commits and return to incremental maintenance when inference turns off. |

## Maintained property paths and ordered windows

Two specialized stateful operators keep recursive paths and top-k slices incremental instead of recomputing whole results on every write.

| Operator | Behavior and bounds | Measurements |
|---|---|---|
| Maintained property paths | Evaluates `+` and `*` over IRIs, inverses, sequences, and alternatives in a fixed-point operator (~40 bytes per reachable pair, `VIEW_STATE` format 2), revisiting only walks touching changed edges and handling cycles on deletion. Zero-length `*` rows follow active graph nodes without extra state. | [Property path views](../benchmarks/writes/RESULTS.md#property-path-views) |
| Ordered windows | Maintains the top `k + m + max(k, 100)` rows for `SELECT` with `ORDER BY` and `LIMIT k OFFSET m`, refilling only when front deletions exhaust the reserve and keeping unprojected order expressions maintained as hidden variables. Live streams emit each row with its `position`, and `SERVICE view:read` preserves tie order across checkpoints. | [Ordered windows in views](../benchmarks/writes/RESULTS.md#ordered-windows-in-views) |

Paths using `?`, negated property sets, nested closures, or closures inside sequences fall back to `recompute` nodes.

## Access control, budgets, and mode changes

View reads enforce dataset grants and explicit memory limits so background maintenance and slow subscribers cannot exhaust server memory.

| Control | Behavior |
|---|---|
| Grants and auditing | Reads succeed when caller grants cover every quad, match the view principal's grants, or include `view:{name}` for explicit declassification. Refusals return `403 view-access`; access decisions cache up to 1,024 entries per caller and view, and audit logs omit graph names. |
| Streamed reads and rewinds | `SERVICE view:read` streams current and stale table versions and rewinds within retained history. Paused readers keep their pinned version charged to the view pool, and versions sharing a local term key share its credit. |
| Circuit and live-queue budgets | Each circuit charges operator state and scratch space to its local limit and the query pool, releasing credit when dropped. Live query limits also cap decoded event queues: overflow triggers a fresh `reset` on the next read, while initial snapshot or unrecoverable diff overflow ends with `over-budget`. |
| Mode changes and reruns | If `SERVICE view:read` must rerun a view query, the child runs under the caller's request budgets and permissions. Reads spanning an inference or aggregate-error mode change honor deadlines and cancellation without holding the registry lock across unrelated passes ([F13 mode-change contract](../specs/F13-incremental-views-and-provenance.md#view-read-deadlines-across-mode-changes)). |

## Internal circuits and provenance

Embedded Rust callers can attach hidden incremental circuits with `Dataset::attach_internal`, checkpointed under `circuits/` with no HTTP routes, view listings, or `view:read` exposure.

`InternalSpec::with_provenance` and `annotated_rows()` attach compaction-safe 128-bit `FactKey` annotations in three modes: `count` tracks derivation multiplicity, `lineage` tracks every contributing quad and negative condition, and `why` tracks minimal witness quad sets bounded by `maxWitnesses` (default 8). Signed counts keep deletions exact, while rows exceeding `maxWitnesses` or produced by `recompute` and `CONSTRUCT` blank nodes are marked truncated. Incremental passes add little latency, whereas `lineage` can expand state up to 80× and `why` up to 8× ([provenance measurements](../benchmarks/writes/RESULTS.md#provenance-annotations)).

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

| Area | Current limitation | Roadmap |
|---|---|---|
| Scope and surfaces | Only post-commit `table` views on `main` are available. `graph` views, commit-time maintenance, WebSocket, MCP, Node, JVM, UI, per-branch views, and `view:witness`/`view:why` on named views remain planned; unsupported stored options (`onFailure: reject`, `declassify: true`) fail with `unsupported-option`. | [Items 17, 429](../ROADMAP-DETAILS.md#contents) |
| Ordered windows | Windows use a sorted vector that shifts trailing rows at large offsets, emit unknown provenance witnesses, fall back to `recompute` for unordered `LIMIT`, unlimited `ORDER BY`, and `DISTINCT` over unprojected order keys, and return unordered rows at past commits. Recomputed live windows omit `position`, skip `coalesceMs` merging, and resume with a `reset`. | [Items 1294–1296](../ROADMAP-DETAILS.md#parts-of-item-17) |
| Property paths | Paths with `?`, negated sets, nested closures, or closures inside sequences recompute; provenance reports one witness; unbound-end paths walk all step subjects; union default graphs can briefly show a stale zero-length `*` row for graph-restricted readers. | [Items 543–546](../ROADMAP-DETAILS.md#performance-follow-ups) |
| Budgets, recovery, and security | Named view builds check `memoryBytes` after a pass and shared circuits inherit their creator's budget. Backups and persistent clones restore views suspended while in-memory clones drop them. Views recompute under inference, run single-threaded per dataset, skip disclosure-guarded graphs, and refuse certain multi-wildcard or clock-reading protection patterns. | [Items 221–224, 227, 401, 1298, 1346, 1347](../ROADMAP-DETAILS.md#contents) |
