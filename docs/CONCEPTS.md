---
description: Datasets, 64-bit term IDs, commits, index generations, snapshots, branches, derived indexes and query budgets in Sparkles.
---

# Core concepts

Sparkles pairs Apache Jena's dataset model and Fuseki's HTTP interface with QLever-style immutable indexes and a transactional overlay. This page introduces each core primitive and links to the reference guide covering it in depth. [Architecture](ARCHITECTURE.md) explains how the engine implements them.

| Primitive | Role | Reference |
|---|---|---|
| Dataset and graphs | Stores quads in one default graph and arbitrary named graphs under a durable UUID. | [Datasets and graphs](#datasets-and-graphs) |
| 64-bit term IDs | Encodes canonical literals inline and dictionary terms in sorted vocabularies across seven permutations. | [Storage](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays) |
| Commits and generations | Serializes writes through a checksummed WAL onto an immutable generation compacted online. | [Commit boundary](ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews) |
| Snapshots and branches | Reads consistent MVCC or point-in-time states and forks lightweight linked branches. | [Versioning and history](storage/README.md#versioning-and-history) |
| Derived indexes | Maintains full-text, vector, spatial, schema and inference views with explicit freshness rules. | [Derived data](ARCHITECTURE.md#derived-data-search-schema-and-inference) |
| Access views and budgets | Filters graphs and triples at the engine layer and bounds memory, rows and time per query. | [Query execution](ARCHITECTURE.md#query-execution-and-where-optimizations-live) |

![64-bit Term ID layout distinguishing inline canonical literals from vocabulary IDs, alongside the MVCC generation, branch, and snapshot timeline](images/term-id-mvcc.svg)

## Datasets and graphs

```mermaid
flowchart LR
    ds["Dataset · Durable UUID"] --> br["Branches · Main and forks"]
    br --> cm["Commits · Monotonic sequence"]
    cm --> gr["Default and Named Graphs"]
    gr --> q["Quads and RDF 1.2 Triple Terms"]
    q --> ev["Reifiers, Annotations and Provenance"]
```

A dataset stores quads across one default graph and any number of named graphs under the SPARQL dataset model. A server hosts one or more named datasets mounted at `/{name}` with Fuseki endpoints underneath, while embedded applications open one dataset via `Dataset::open` or manage several through a `Catalog`.

Each persistent dataset carries a durable UUID and its own directory protected by a process lock while open. Jena's special graph IRIs keep their standard behavior: `urn:x-arq:DefaultGraph` selects the stored default graph and `urn:x-arq:UnionGraph` selects the union of all named graphs.

## Terms and indexes

Every RDF term maps to a 64-bit ID, turning each quad into four IDs stored across seven sorted, compressed permutations. Any triple or quad pattern resolves through a range scan on the permutation matching its bound positions.

```mermaid
flowchart LR
    term["RDF term"] --> canonical{"Canonical literal within 60 bits?"}
    canonical -->|"yes"| inline["Inline ID · 4-bit tag, 60-bit value"]
    canonical -->|"no"| vocab["Vocabulary ID · Sorted dictionary"]
    inline --> quad["Quad · 4 IDs"]
    vocab --> quad
    quad --> perms["Seven Permutations · SPO, SOP, PSO, POS, OSP, OPS, GSPO"]
```

| Representation | Stored terms | Identity behavior |
|---|---|---|
| Inline ID | Canonical integers, decimals, doubles, booleans and dates that fit in 60 bits without loss. | Enables dictionary-free comparisons and arithmetic; integers above signed 60-bit bounds such as `"1152921504606846976"^^xsd:integer` (2^60) go to the vocabulary. |
| Vocabulary ID | IRIs, blank nodes, strings, RDF 1.2 triple terms and non-canonical or wide literals. | Preserves exact lexical identity so `"01"^^xsd:integer` and `"1"^^xsd:integer` stay distinct RDF terms while comparing equal as numbers, matching Jena rather than QLever's lossy inlining. |

[Storage](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays) covers permutation compression, block frames and vocabulary domains in detail.

## Writes, snapshots and history

Writes append to a small delta layered over an immutable index generation. Readers observe one consistent MVCC snapshot at a time, and compaction folds deltas into a replacement generation without pausing writers during the rebuild.

```mermaid
stateDiagram-v2
    [*] --> LiveGeneration: Bulk load or initial write
    state LiveGeneration {
        [*] --> DeltaAndWAL: Serialized commits
        DeltaAndWAL --> PublishedSnapshot: Atomic MVCC publish
        PublishedSnapshot --> DeltaAndWAL: Next write
    }
    LiveGeneration --> SupersededGeneration: Online compaction or bulk replace
    SupersededGeneration --> RetainedHistory: Pinned by snapshot, retention window or branch
    SupersededGeneration --> Reclaimed: No active readers or holds
    RetainedHistory --> Reclaimed: Pin removed or retention expires
    Reclaimed --> [*]: 410 History Gone
```

### Commits and receipts

Every write that changes stored quads produces a commit with a gap-free sequence number, timestamp, net insert and delete counts, and an optional message and change digest. Writes return a receipt and HTTP responses expose the commit sequence in the `Sparkles-Commit` header. A write with no net change returns the current head without allocating a new commit.

A single writer per store serializes commits through a checksummed write-ahead log while concurrent readers read published MVCC snapshots. [The commit boundary](ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews) details write guards, dry-run previews and durability fences.

### Generations and compaction

Index data resides in an immutable generation (`gen-NNNN`) containing seven sorted, compressed permutations. Ordinary writes land in an in-memory delta backed by the write-ahead log. Online compaction builds a new generation from a snapshot while concurrent writes continue, then switches atomically. Servers trigger compaction automatically when delta size, base-index share or age crosses configured thresholds, while large bulk loads bypass the delta and publish a replacement generation directly.

### History and branches

The `at` selector reads an earlier state from any commit whose generation remains retained so Sparkles can reconstruct it from base indexes and WAL replay:

| Selector | Format example | Resolves to |
|---|---|---|
| Commit sequence | `commit:42` | Exact dataset state at commit 42. |
| Timestamp | `time:2026-09-30T14:03:11Z` | Latest commit at or before the UTC timestamp. |
| Named snapshot | `snapshot:NAME` | Pinned commit retained until the snapshot is removed. |

Without named snapshots or a retention window, only the active generation stays on disk, keeping commits since the last compaction or bulk load readable. Compaction or bulk replacement advances that boundary, and reads before it return `410 History Gone`. Named snapshots and retention windows pin older generations so their commits stay readable.

Branches fork from any readable commit, share immutable base files with their parent until compaction and merge back via conflict-checked three-way merges. [Versioning and history](storage/README.md#versioning-and-history) covers selectors, retention policies and merge workflows.

## Queries, reasoning and access views

Every query binds one snapshot through the caller's access view, plans once with statistics and runs under explicit budgets, pulling from derived indexes and stored inferences where applicable.

```mermaid
flowchart LR
    sparql["SPARQL query"] --> snap["MVCC snapshot"]
    snap --> access["Access view"]
    access --> planner["Cost planner"]
    derived["Text, vector and spatial indexes"] --> planner
    inferred["Stored inferences"] --> planner
    planner --> exec{"Execution mode"}
    exec -->|"Small plan"| eager["Eager · Columnar tables"]
    exec -->|"Large scan or group"| cursor["Cursor · Batches and spill"]
    eager --> results["Budgeted results"]
    cursor --> results
```

### Derived indexes

Full-text, vector and spatial indexes, materialized inferences and incremental views derive from stored quads and update after commits. They are configured per dataset under three distinct consistency guarantees:

| Facility | Snapshot alignment | Historical and staleness behavior |
|---|---|---|
| Vector and spatial indexes | Answers reflect the exact snapshot bound by the query. | Follow generation snapshots with exact or unindexed fallback when an index is absent. |
| Full-text index | Answers reconcile candidates against the query's snapshot. | Live-generation commits stay searchable within the adjustment budget; older generations require a named snapshot created with `text: true` ([full-text search](search/README.md#full-text-search)). |
| Materialized inferences | Reads stored results of the most recent reasoning run. | Can lag after deletes until manual or automatic reasoning reruns; stale reads emit `Sparkles-Inferences` such as `stale; commits-since=3` for the queried commit, whereas `GET /$/reason/{ds}` reports head freshness. |

[Derived data](ARCHITECTURE.md#derived-data-search-schema-and-inference) details how each facility tracks commits, and [reasoning](reasoning/README.md) documents the reasoners.

### Access views

When authentication is enabled, grants restrict callers to selected graphs and triple protections hide individual triples. Every read path, including derived search and schema statistics, executes against that filtered view, and writes touching forbidden quads fail before commit. [Access control](server/README.md#access-control-and-security) covers grant configuration and triple protections.

### Execution modes and budgets

| Mechanism | Default behavior | Bounds and spill |
|---|---|---|
| Eager execution | Materializes columnar tables for small and non-streamable plans. | Bounded by per-query memory, row and time limits. |
| Streaming cursors | Automatic mode streams large scans and groupings in bounded batches over HTTP and in the CLI. | With disk spill enabled, oversized sorts, groupings and joins spill to disk instead of failing. |
| Caller overrides | Clients can tighten query limits per request. | Callers can never raise limits above server-configured ceilings. |

[Query execution](ARCHITECTURE.md#query-execution-and-where-optimizations-live) covers join planning, eager tables, cursors and disk spill in detail.
