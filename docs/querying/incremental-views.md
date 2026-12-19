---
description: Incremental materialized views (IVM), SSE live queries, maintained property paths, ordered windows, access grants, memory budgets, and provenance circuits.
---

# Incremental views and live queries

Sparkles updates [table views](../API.md#incremental-views) after relevant commits and streams live query diffs over SSE ([design](../specs/F13-incremental-views-and-provenance.md), [Querying](README.md)).

```mermaid
flowchart TD
    commit["Commit Changes"] --> filter["Affected Pattern Filter"]
    filter -->|"unrelated"| skip["Skip Pass"]
    filter -->|"matching"| circuit["Z-Set & Path Circuit"]
    circuit --> state["Versioned Table / Window"]
    state -->|"checkpoint"| log["Change Log & State"]
    state --> read["SERVICE view:read"]
    state --> sse["GET /{ds}/live SSE"]
```

## Maintained table views and SSE live queries

Sparkles compiles `SELECT` and `CONSTRUCT` views into Z-set circuits over BGPs, `GRAPH`, `FILTER`, `BIND`, `UNION`, `OPTIONAL`, `MINUS`, `EXISTS`, `VALUES`, `DISTINCT`, subqueries, `GROUP BY`, `HAVING`, and supported paths. Unsupported operators fall back to whole-query `recompute` with exact multiset semantics.

- Unrelated commits skip the view pass, identical queries under identical grants share one circuit, and state checkpoints and recovers from the change log.
- `MIN`, `MAX`, `GROUP_CONCAT`, and `SAMPLE` keep per-group ordered multisets (16 bytes per distinct value), preserving `ORDER BY` for `GROUP_CONCAT` and keeping `SAMPLE` stable while its value remains present.
- Live queries and views are available over `GET /{ds}/live` (`Last-Event-ID` resume), `SERVICE view:read`, Rust `Dataset::views` and `live`, CLI `sparkles views` and `query --live`, and Python `Dataset.views` and `live`.
- Enabling RDFS on read or default-graph materialization switches views to `recompute` on relevant commits and returns them to incremental mode once inference turns off.

Each [SSE snapshot or reset](../API.md#live-queries) replaces the previous answer only
when its final page arrives. Until then the client keeps the complete answer and its
event id together. On disconnect the client discards the partial pages and resumes
from that id, or repeats the original request if no id has arrived. A row's `count`
gives its multiplicity and defaults to one.

The HTTP stream reads one page at a time from the same result version and checks
access again before sending each page. Pages normally hold up to 10,000 rows or
1 MiB. A single wider row can have a page of its own if it fits the remaining
grants and the 8 MiB row ceiling. A diff that cannot fit atomically triggers a
reset. If the replacement cannot fit, the stream ends with an error and the
client reconnects from its last complete answer. The server counts each
authenticated principal's open subscriptions across datasets, including
paused streams. With authentication disabled, connections share the overall
live query limit.

## Maintained property paths and ordered windows

Sparkles maintains recursive paths and top-k slices incrementally via stateful operators.

- Property paths evaluate `+` and `*` over IRIs, inverses, sequences, and alternatives (~40 bytes per reachable pair, `VIEW_STATE` v2), revisiting changed edges and handling deletion cycles. Zero-length `*` tracks active graph nodes without extra state, including hidden named-graph existence changes over the union default graph ([benchmarks](../benchmarks/writes/RESULTS.md#property-path-views)), while `?`, negated property sets, nested closures, and closures inside sequences fall back to `recompute`.
- Ordered windows maintain the top `k + m + max(k, 100)` rows for `ORDER BY` with `LIMIT k OFFSET m`, refilling when front deletions exhaust the reserve and keeping unprojected order keys hidden. Live streams emit `position`, and `SERVICE view:read` preserves ties across checkpoints ([benchmarks](../benchmarks/writes/RESULTS.md#ordered-windows-in-views)).

## Access control, budgets, and mode changes

Sparkles enforces dataset grants and explicit memory limits on view reads and live subscribers.

- View reads succeed when caller grants cover all quads, contain the view principal's grants (including multi-wildcard IRI patterns, snapshot-decided protection masks and policy-resolved detached views), or include `view:{name}` for declassification (`403 view-access` otherwise, with a 1,024-entry cache per caller and view and audit logs that omit graph names).
- `SERVICE view:read` and Rust `ViewRows` stream current or stale versions in bounded chunks and rewind retained history, charging paused readers' pinned versions to the view pool while sharing credit for shared term keys.
- A named view applies `memoryBytes` during builds and refills. A circuit shared with live queries or other views uses the largest active budget during a pass and checks the resulting state against each consumer’s limit.
- Circuits charge operator state and scratch space to local and query pools and release credit on drop. Live-queue overflow triggers `reset`, and unrecoverable snapshot or diff overflow fails with `over-budget`.
- `SERVICE view:read` reruns use caller budgets and grants, and reads spanning inference or aggregate-error mode changes honor deadlines and cancellation without holding the registry lock ([spec](../specs/F13-incremental-views-and-provenance.md#view-read-deadlines-across-mode-changes)).

## Internal circuits and provenance

Embedded Rust callers attach hidden circuits via `Dataset::attach_internal`, checkpointed under `circuits/` with no HTTP or `view:read` exposure.

`InternalSpec::with_provenance` and `annotated_rows()` attach 128-bit `FactKey` annotations: `count` (multiplicity), `lineage` (contributing quads and negative conditions, up to 80× state), and `why` (minimal witness sets capped by `maxWitnesses`, default 8, up to 8× state; [benchmarks](../benchmarks/writes/RESULTS.md#provenance-annotations)). Signed counts keep deletions exact; overflows, `recompute`, and `CONSTRUCT` blank nodes mark truncated.
