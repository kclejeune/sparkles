---
description: Incremental materialized views (IVM), SSE and WebSocket live queries, maintained property paths, ordered windows, access grants, memory budgets, and provenance circuits.
---

# Incremental views and live queries

Sparkles updates [table views](../API.md#incremental-views) after relevant commits and streams live query diffs over SSE and WebSocket ([design](../specs/F13-incremental-views-and-provenance.md), [Querying](README.md)).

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

## Maintained table views and live queries

Sparkles compiles `SELECT` and `CONSTRUCT` views into Z-set circuits over BGPs, `GRAPH`, `FILTER`, `BIND`, `UNION`, `OPTIONAL`, `MINUS`, `EXISTS`, `VALUES`, `DISTINCT`, subqueries, `GROUP BY`, `HAVING`, and supported paths. Unsupported operators fall back to whole-query `recompute` with exact multiset semantics.

- Unrelated commits skip the view pass, identical queries under identical grants share one circuit, and state checkpoints and recovers from the change log.
- `MIN`, `MAX`, `GROUP_CONCAT`, and `SAMPLE` keep per-group ordered multisets (16 bytes per distinct value), preserving `ORDER BY` for `GROUP_CONCAT` and keeping `SAMPLE` stable while its value remains present.
- Live queries and views are available over `GET /{ds}/live` (`Last-Event-ID` resume), `SERVICE view:read`, Rust `Dataset::views` and `live`, CLI `sparkles views` and `query --live`, and the Python and Node.js `Dataset.views` and `live` APIs. The JVM exposes `views()` and `live(query)` on the dataset graph.
- Node.js iterators release a subscription on return, abort or dataset close. A JVM `LiveQuery` delivers changes through `next()` or a listener on the calling thread. Closing it wakes a waiting reader.
- The embedded Node.js and JVM `views.read` calls return all counted rows in one document. Each row contains RDF terms in N-Triples syntax, null for unbound columns and a count. Large reads can use `SERVICE view:read` through a streaming query instead.
- [MCP view tools](../USAGE.md#choose-mcp-tools) check the caller's grants. A watch ends with its session. A single event that exceeds the server's row or byte limit closes the resource.
- Unrestricted circuits compile the RDFS rewrite at the initial snapshot and again when the schema changes. Each default triple pattern reads the set union of stored and materialized triples. Unsupported rewrites, dataset clauses and restricted reads retain whole-query evaluation.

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
live query limit. SSE and WebSocket connections bind to the authorized
branch name and UUID. Renaming a branch ends those connections even when
the original name is restored.

### WebSocket subscriptions

`GET /{ds}/live/ws` upgrades to a WebSocket. Each JSON text message starts
or cancels a subscription. The client chooses a unique string id of 1 to
128 bytes for each active query. Both transports share the live query limits.

```json
{"id":"teams","query":"SELECT ?team WHERE { ?team a <urn:Team> }","coalesceMs":50}
```

An optional `after` such as `"commit:42"` resumes a completed answer.
Each reply contains the subscription `id`, the SSE event name in `event`
and the event payload in `data`. Pages for different ids may interleave.
`{"id":"teams","unsubscribe":true}` releases one subscription.
Closing the connection releases them all.

### Branches, history and worker threads

Definitions belong to `main`. A definition with `"branches":["main","dev-*"]`
maintains a separate result on each matching open branch. A persistent branch can
share the source's checkpoint at the fork commit for a matching unrestricted view.
Otherwise it builds from its own snapshot. A rename updates which definitions apply, and a
merge updates the target from the merge commit.

Management requires admin access on every selected branch, including branches
removed by an edit. Wildcard selectors require admin access on all branches.
The server resolves the named principal or authenticated definer separately on
each branch. A rebuild on `main` also resumes matching suspended branch views.
The published plan describes the original query and excludes schema constants
introduced by inference.

`keepCommits` requests a number of recent diffs to retain in memory. A larger
value consumes more of the circuit's budget. Memory pressure can evict old diffs,
and a restart drops them all. For an older `?at=` read Sparkles can rerun the
query at the requested snapshot if that snapshot remains available. The
`Sparkles-View: evaluated` response header identifies this fallback when the
read opens before response headers are sent.

`serve --view-threads N` sets the size of the shared worker pool. The default
uses the available parallelism. The pool dispatches one dataset round at a time.
Workers process independent circuits in parallel and finish each pass before
taking another. Each circuit applies commits in order. Ordinary
join probes above 10,000 changed rows divide the work by join key and share read-only
arrangements. Each partition charges its temporary output to the circuit budget.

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


### Reading witnesses

A named definition accepts `provenance` values `none`, `count`, `lineage` and
`why`. The following query lists the input triples of each retained witness
for a view defined with `"provenance":"why"`.

```sparql
PREFIX view: <urn:x-sparkles:view#>
SELECT ?team ?w ?triple ?graph WHERE {
  SERVICE view:read {
    [] view:name "teams" ; view:bind ?team ; view:witness ?w ;
       view:support ?triple ; view:supportGraph ?graph .
  }
}
```

`view:supportSubject`, `view:supportPredicate` and `view:supportObject`
bind the individual terms. `view:witnessesTruncated` indicates incomplete
support. The named relation reports positive quads and sets this flag when
a witness also depends on a `MINUS` or unmatched `OPTIONAL` condition.
For a CONSTRUCT result, `SERVICE view:why` takes a `view:name` and
a ground triple term such as `view:triple <<( <urn:s> <urn:p> <urn:o> )>>`.
Witnesses refer to the current result. A named read grant alone cannot reveal
support. The caller needs access to the underlying data.

`POST /{ds}/sparql?provenance=why` adds a `provenance` member to each
SPARQL JSON binding for an unordered incremental SELECT over stored data.
The request uses a private circuit and keeps no state after the response.
The query memory budget covers decoded support terms, JSON encoding scratch
space and the response buffer during construction. The transfer budget covers
the encoded response until the client receives it.
