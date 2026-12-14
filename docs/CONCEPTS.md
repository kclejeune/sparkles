---
description: Datasets, 64-bit term IDs, commits, index generations, snapshots, branches, derived indexes and query budgets in Sparkles.
---

# Core concepts

Every Sparkles query evaluates against one **graph** scope and one **commit** revision. Graphs partition facts inside a dataset; commits identify immutable dataset versions.

## Datasets and graphs

A dataset contains one default graph and any number of named graphs. Each N-Quad records subject, predicate, object, and graph:

```text
<urn:work:7> <urn:artist> <urn:artist:1> <urn:catalog> .
```

```sparql
SELECT ?artist WHERE {
  GRAPH <urn:catalog> { <urn:work:7> <urn:artist> ?artist }
}
```

The server mounts datasets at `/{name}`. Embedded code opens stores with `Dataset::open` or manages multiple datasets via `Catalog`. Persistent datasets have a durable UUID and an exclusive [process lock](integrations/README.md#runtime-ownership-locking-and-recovery). Jena's `urn:x-arq:DefaultGraph` selects the default graph; `urn:x-arq:UnionGraph` selects the union of all named graphs.

## Writes, snapshots and history

Sparkles uses MVCC so concurrent readers see a stable snapshot while one writer commits. Pinning commit 5 as `before` and updating `<urn:artist:1>` to `<urn:artist:2>` produces commit 6: head returns `<urn:artist:2>`, while `?at=snapshot:before` and in-flight commit 5 readers see `<urn:artist:1>`.

![Pinned snapshot keeps commit 5 while head shows commit 6](images/term-id-mvcc.svg)

[Full-size timeline](images/term-id-mvcc.svg) · [Two-commit example](storage/versioning.md#time-travel-and-snapshots).

### Commits and receipts

Each commit records a sequence number, UTC timestamp, net inserted and deleted quad counts, and an optional message and digest. Write receipts return this metadata, omitting both quad counts and the change digest for restricted callers, while the `Sparkles-Commit` HTTP header carries only the commit sequence number. No-op updates return the current head without advancing the sequence.

One writer serializes commits through a checksummed WAL ([commit boundary](ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)).

### Generations and compaction

An immutable **generation** stores base permutation indexes; ordinary writes append to a WAL-backed delta overlay. Online compaction builds a replacement generation while writers continue, briefly locking the writer to catch up and switch. [Bulk loads](storage/README.md#transactions-and-durability) publish generations directly. Superseded generations stay on disk until active readers and retention holds release them.

```mermaid
stateDiagram-v2
    [*] --> Active
    Active --> Active: Publish a delta
    Active --> Superseded: Switch generations
    Superseded --> Retained: Reader or retention hold
    Superseded --> Reclaimed: No holds
    Retained --> Reclaimed: Last hold released
    Reclaimed --> [*]
```

### History and branches

Named snapshots pin commits across compaction. Branches fork from readable commits, share base files, accept independent commits, and merge via conflict-checked three-way merges.

Select historical states with HTTP `at` or CLI `--at`:

| Selector | Selected state |
|---|---|
| `commit:5` | Dataset at commit 5 while retained. |
| `snapshot:before` | Pinned commit until expiry or removal. |
| `time:2026-09-30T14:03:11Z` | Latest commit at or before the UTC time. |

Reclaimed history returns `410 History Gone`. See [Versioning and history](storage/versioning.md).

## Terms and indexes

Sparkles encodes RDF terms as 64-bit tagged IDs across seven sorted permutations. Canonical values (`"1"^^xsd:integer`) store inline; non-canonical spellings (`"01"^^xsd:integer`) stay in the vocabulary so numeric equality holds while `sameTerm` returns false.

![Inline vs vocabulary term IDs for integer one](images/term-id-encoding.svg)

[Full-size diagram](images/term-id-encoding.svg) · [Index layout](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).

## Queries, reasoning and access views

The [query planner](querying/README.md#planning-and-execution) evaluates one snapshot through the caller's access view using index statistics.

### Derived indexes

| Facility | Snapshot alignment | Historical and staleness behavior |
|---|---|---|
| Vector / spatial | Exact query snapshot. | Follows generation snapshots; falls back to exact or unindexed scan when absent. |
| Full-text | Reconciles candidates against snapshot. | Live-generation commits stay searchable within budget; older generations need a `text: true` snapshot ([full-text](search/README.md#full-text-search)). |
| Inferences | Latest reasoning run. | Can lag after deletes; stale reads emit `Sparkles-Inferences` (`stale; commits-since=3`), while `GET /$/reason/{ds}` reports head freshness. |

See [Derived data](ARCHITECTURE.md#derived-data-search-schema-and-inference) and [reasoning](reasoning/README.md).

### Access views

With auth enabled, grants restrict graphs and triple protections mask individual quads across reads, search, and schema stats; writes touching forbidden quads fail before commit ([access control](server/README.md#access-control-and-security)).

### Execution modes and budgets

| Mode | Default behavior | Bounds and spill |
|---|---|---|
| Eager | CLI text output, initial bindings, write transactions. | Bounded by memory, row, and time limits. |
| Cursors | Default for automatic reads. | Spills oversized sorts, groups, and joins when enabled. |
| Overrides | Callers can tighten per-request limits. | Cannot exceed server ceilings. |

See [Query execution](ARCHITECTURE.md#query-execution-and-optimizations).
