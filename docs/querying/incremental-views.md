---
description: Incremental materialized views (IVM), SSE and WebSocket live queries, maintained property paths, ordered windows, access grants, budgets, and provenance circuits.
---

# Incremental views and live queries

Polling expensive SPARQL queries wastes CPU and misses intermediate changes. Sparkles
compiles [table views](../API.md#incremental-views) into incremental Z-set circuits and
pushes live diffs over SSE and WebSocket
([design](../specs/F13-incremental-views-and-provenance.md), [Querying](README.md)).

Asynchronous table and [graph views](#graph-views) are core complete across branches,
inferred data, provenance, MCP, language bindings, and the web UI. Table views can also be
[maintained at commit](#maintenance-at-commit). Commit-time graph views remain open.
Backups or clones restore views suspended
([feature index](../FEATURES.md#querying),
[limits](../guides-limitations.md#querying)).

```mermaid
flowchart TD
    commit["Commit Changes"] --> filter["Affected Pattern Filter"]
    filter -->|"unrelated"| skip["Skip Pass"]
    filter -->|"matching"| circuit["Z-Set & Path Circuit"]
    circuit --> state["Versioned Table / Window"]
    state -->|"checkpoint"| log["Change Log & State"]
    state --> read["SERVICE view:read"]
    state -->|"graph views"| graph["view commit to a named graph"]
    state --> sse["GET /{ds}/live SSE / WS"]
```

## Maintained table views and live queries

Sparkles compiles `SELECT` and `CONSTRUCT` views into Z-set circuits over BGPs, graphs,
filters, bindings, unions, optionals, negation, subqueries, grouping, and supported paths.
Unsupported operators fall back to whole-query recomputation with exact multiset semantics.

- **Sharing and recovery:** unrelated commits skip the pass, identical queries under identical grants share one circuit, and state checkpoints to the change log.
- **Aggregates:** `MIN`, `MAX`, `GROUP_CONCAT`, and `SAMPLE` keep ordered multisets (16 bytes per distinct value), preserving ordering and stable sample values.
- **Transports and bindings:** live queries and views run over SSE, WebSocket, `SERVICE view:read`, `sparkles views`, CLI `query --live`, and Rust, Python, Node.js, and JVM APIs. Embedded reads return one counted document; stream large reads with `view:read`.
- **MCP and inference:** MCP view tools check caller grants and end with their session; oversized events close the resource. Unrestricted circuits compile RDFS rewrites at snapshot time and refresh on schema changes.

SSE and WebSocket streams deliver one page per read (up to 10,000 rows or 1 MiB, or one
wide row up to 8 MiB), rechecking access on every page. A diff that cannot fit atomically
triggers a reset. If the replacement answer also cannot fit, the stream ends with an error
and the client reconnects from its last complete answer (or repeats the original request if
no event ID has arrived). Connections bind to the authorized branch name and UUID, so
renaming a branch ends them even when the original name is restored. Active subscriptions
count toward per-principal limits (or the global limit without authentication).

### WebSocket subscriptions

A WebSocket upgrade at `GET /{ds}/live/ws` multiplexes subscriptions with client-chosen
string IDs (1–128 bytes), sharing limits with SSE. Send a JSON text frame to subscribe or
cancel, with optional `after` (such as `"commit:42"`) to resume from a completed answer.

```json
{"id":"teams","query":"SELECT ?team WHERE { ?team a <urn:Team> }","coalesceMs":50}
```

```mermaid
sequenceDiagram
    participant C as Client
    participant S as Sparkles (/live or /live/ws)
    C->>S: Subscribe (id, query, optional after / Last-Event-ID)
    S-->>C: Snapshot or reset pages (event + data, version pinned)
    Note over C,S: Client replaces prior answer only on final page
    alt Diff or replacement fits
        S-->>C: Incremental diff (or reset if diff exceeds page limit)
    else Replacement cannot fit
        S-->>C: End stream with error
        Note over C,S: Reconnect from last complete ID (or repeat request if none)
    end
    C->>S: Unsubscribe {id, unsubscribe: true} or disconnect
    Note over C,S: On disconnect, discard partial pages and resume from last complete ID
```

Pages for different IDs may interleave. Unsubscribe with
`{"id":"teams","unsubscribe":true}`, or close the socket to release all subscriptions.

For a query with `ORDER BY`, each message that completes an answer carries a `resume` value
to send as `after`, which names the order as well as the commit.

### Maintenance at commit

A table view defined with `"maintenance": "commit"` is maintained [inside each commit](../API.md#views-maintained-at-commit).
No reader sees a commit without the view, and the pass adds its time to the write. The
view's plan must be incremental throughout, and its dataset leaves group commit while
the view exists. `"onFailure": "reject"` refuses a write that the view cannot follow with
`409 view-maintenance`, where the default publishes the write and suspends the view.
Opening the dataset brings such views to the head first, so they apply from the first write.
Such a view does not share its circuit with live queries.

### Graph views

A CONSTRUCT view with `"mode": "graph"` keeps its result as the triples of a named graph,
so ordinary triple patterns, the Graph Store and exports read it. This definition writes
`urn:x-sparkles:view:colleagues`:

```sh
curl -X PUT localhost:3030/$/views/org/colleagues -H 'content-type: application/json' -d '{
  "query": "PREFIX org: <http://www.w3.org/ns/org#> CONSTRUCT { ?a <urn:colleague> ?b } WHERE { ?a org:memberOf ?t . ?b org:memberOf ?t }",
  "mode": "graph"
}'
```

Each maintenance round writes the net changes of every graph view in one commit of kind
`view`, by the author `urn:x-sparkles:principal:views`. A view does not read its own
output, so its commits do not make it run again. After a restart or a rebuild the view
compares its whole result with the graph and writes only the difference.

- **Reserved graph:** other writes to the graph fail with `409 view-graph`, including `CLEAR ALL` while the graph holds triples. `graph` names another IRI, and a graph that already holds data is refused. A view that moves to another graph keeps the former one reserved until the new definition is stored.
- **Minted nodes:** each distinct solution gives a template's blank node the same skolem IRI, `urn:x-sparkles:view:{name}:{hash}`, so commits never rename them.
- **Tasks and memory:** the first evaluation runs as a `view-build` task, and cancelling it, also while it waits for a task slot, suspends the view until a rebuild. Each task reports its own evaluation, so cancelling an earlier task leaves a later rebuild running, and a task whose evaluation was replaced before it finished fails as `superseded`. When the server has too many waiting tasks to admit the task, it ends as `cancelled` and the view is suspended in the same way. A cancellation before the commit leaves the graph unchanged. Comparing a result with its graph counts against `memoryBytes`, and a view over its budget is suspended and leaves its graph unchanged. Three commits in a row that exceed the pass timeout also suspend it, and waiting for another writer does not count.
- **Branches:** each selected branch writes the graph from its own data. Merges, reverts and cherry-picks leave view graphs out, and the target's view then writes the result of the merged data.
- **Deletion:** `DELETE` keeps the triples in what becomes an ordinary graph. `?dropGraph=true` deletes them on every branch, which needs `admin` on all of them, and earlier commits still hold them.

#### Read restrictions and declassification

A graph view can restate data that a policy hides from some readers. While a protection or
a grant limited to some graphs restricts reads of the dataset, a graph view therefore needs
`"declassify": true`, and the audit log records who released which graph.

A view without `declassify` marks its graph when it first writes it. Under a restricting
policy only administrators read a marked graph, now or at a past commit, even after the
view and its triples are deleted. Installing such a policy first suspends every graph view
without `declassify`. `GET /$/view-graphs/{ds}` lists the marks, and
`POST /$/view-graphs/{ds}/declassify` removes one and records it in the audit log.

```mermaid
flowchart TD
    write["Undeclassified view writes its graph"] --> mark["Graph is marked"]
    mark --> policy{"Policy restricts reads?"}
    policy -->|"no"| all["Readers of the graph"]
    policy -->|"yes"| admin["Administrators only"]
    admin -->|"declassify, audited"| all
```

The marks live in `view-graphs.json`, which backups and clones carry. Replicas do not
receive them, so a primary refuses to replicate a dataset that has a marked graph. When the
file is missing or does not match the digest in `managed.json`, callers below `admin` read
no graph of a restricted dataset and writes are refused until the file is restored. The same
holds when `managed.json` is lost, or replaced by an older one that does not record the marks.

### Branches, history, and worker threads

Definitions live on `main` and select open branches with `"branches":["main","dev-*"]`.
Persistent branches can share checkpoints at the fork commit for matching unrestricted
views; renames and merges update affected views automatically. Management requires admin
access on every selected branch (or all branches for wildcards).

- **History retention:** `keepCommits` keeps recent diffs in memory within the circuit budget; pressure evicts old diffs and restarts drop them. Older `?at=` reads rerun at retained snapshots and emit `Sparkles-View: evaluated`.
- **Worker pool:** `--view-threads N` sizes the shared pool (default: available parallelism). Workers run independent circuits in parallel per dataset round; join probes above 10,000 changed rows partition by join key. While one dataset's round has the workers, up to N other datasets run their passes on their own threads, so at most 2N passes run at once.

## Maintained property paths and ordered windows

- **Property paths:** `+` and `*` over IRIs, inverses, sequences, and alternatives (~40 bytes per reachable pair, `VIEW_STATE` v2) revisit changed edges and handle deletion cycles. Zero-length closures track active nodes without extra state; `?`, negated sets, nested closures, and closures in sequences fall back to recomputation ([benchmarks](../benchmarks/writes/RESULTS.md#property-path-views)).
- **Ordered windows:** the top `k + m + max(k, 100)` rows for `ORDER BY` with `LIMIT k OFFSET m` are kept in counted blocks, so a pass costs about the same at any offset. An exhausted reserve is refilled from maintained state or from the query engine's bounded top-k ([benchmarks](../benchmarks/writes/RESULTS.md#ordered-windows-in-views)).
- **Other ordered queries:** `ORDER BY` without `LIMIT` keeps every row in order within the view's budget, and `DISTINCT` may be ordered by a variable it does not project. Each row of a window carries the witnesses of its input row.
- **Unordered limits:** `LIMIT` without `ORDER BY` reports the first rows in the order of their N-Triples forms, compared column by column. The choice depends only on the data, and these rows have no positions.
- **Reads in order:** `SERVICE view:read` returns an ordered view's rows in order, also for commits kept by `keepCommits`, and ties keep their order across checkpoints.
- **Positions:** live streams emit `position`, including for queries evaluated again as a whole. Diffs merged by `coalesceMs` and the diff of a [resume](../API.md#live-queries) carry positions too.

## Access control, budgets, and mode changes

View reads succeed when caller grants cover all quads, contain the view principal's grants
(with a 1,024-entry cache per caller and view), or hold `view:{name}` for declassification.
Denied reads return `403 view-access` and omit graph names from audit logs.

- **Streaming reads:** `SERVICE view:read` and Rust `ViewRows` stream bounded chunks, charging paused readers' pinned versions to the view pool while sharing credit for shared keys.
- **Budgets:** named views enforce `memoryBytes` on builds and refills. Shared circuits run with the largest active budget and check resulting state against each consumer. Queue overflow triggers `reset`; unrecoverable overflow fails with `over-budget`.
- **Mode changes:** `SERVICE view:read` reruns apply caller budgets and honor deadlines across inference or aggregate-error mode changes ([spec](../specs/F13-incremental-views-and-provenance.md#view-read-deadlines-across-mode-changes)).

## Internal circuits and provenance

Embedded Rust callers attach hidden circuits via `Dataset::attach_internal`, checkpointed
under `circuits/` with no HTTP exposure. `InternalSpec::with_provenance` and
`annotated_rows()` attach 128-bit fact-key annotations
([benchmarks](../benchmarks/writes/RESULTS.md#provenance-annotations)):

- **Count (`count`):** tracks row multiplicity.
- **Lineage (`lineage`):** records contributing quads and negative conditions (up to 80× state).
- **Witnesses (`why`):** keeps minimal witness sets capped by `maxWitnesses` (default 8, up to 8× state).

Overflows, recomputation, and `CONSTRUCT` blank nodes mark annotations truncated.

### Reading witnesses

Named view definitions accept `none`, `count`, `lineage`, or `why` provenance modes.
This query reads the input triples for each retained witness:

```sparql
PREFIX view: <urn:x-sparkles:view#>
SELECT ?team ?w ?triple ?graph WHERE {
  SERVICE view:read {
    [] view:name "teams" ; view:bind ?team ; view:witness ?w ;
       view:support ?triple ; view:supportGraph ?graph .
  }
}
```

Use `view:supportSubject`, `view:supportPredicate`, and `view:supportObject` for individual
terms; `view:witnessesTruncated` flags incomplete support (including negation or unmatched
optionals).

For `CONSTRUCT` results, call `SERVICE view:why` with `view:name` and a ground triple
term. Callers need read access to the underlying data, not only the view grant.

Ad hoc queries support `POST /{ds}/sparql?provenance=why` on unordered incremental
`SELECT` queries over stored data using a private, non-persistent circuit charged to the
query and transfer budgets.
