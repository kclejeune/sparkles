---
description: Datasets, 64-bit term IDs, commits, index generations, snapshots, branches, derived indexes and query budgets in Sparkles.
---

# Core concepts

When comparing query results, first check the graph and the revision.
A **graph** groups facts, and a **commit** identifies a version of the
dataset. The same query can return different answers when either changes.

The examples below follow one catalog entry through a correction. They
show how to select the graph, keep an earlier version and read it again.

## Datasets and graphs

A dataset contains a default graph and any number of named graphs. This line
of N-Quads records the work, the relationship, the artist and the graph, in
that order.

```text
<urn:work:7> <urn:artist> <urn:artist:1> <urn:catalog> .
```

The fourth term makes this a **quad**. A query can select just the catalog,
even when another graph in the same dataset gives a different attribution.

```sparql
SELECT ?artist WHERE {
  GRAPH <urn:catalog> { <urn:work:7> <urn:artist> ?artist }
}
```

A server mounts each named dataset at `/{name}`. Embedded applications use
`Dataset::open` or manage several datasets through a `Catalog`. A persistent
dataset has a durable UUID and a [process lock](integrations/README.md#runtime-ownership-locking-and-recovery).
Jena’s `urn:x-arq:DefaultGraph` selects the stored default graph and
`urn:x-arq:UnionGraph` selects the union of all named graphs.

## Writes, snapshots and history

Suppose commit 5 contains the quad above. A curator pins that state as
`before`, then replaces the artist with `urn:artist:2` in one update at commit 6.
The query now returns `urn:artist:2`. The same query with
`?at=snapshot:before` still returns `urn:artist:1`, as does a reader that
started at commit 5 and is still running.

![The pinned snapshot keeps the original attribution at commit 5 while the current catalog shows the correction at commit 6](images/term-id-mvcc.svg)

[Open the full-size timeline](images/term-id-mvcc.svg) or
[try a two-commit example](storage/versioning.md#time-travel-and-snapshots).

### Commits and receipts

Each commit records a sequence number, timestamp and net counts of inserted and
deleted quads. The correction above inserts one quad and deletes one. A commit
can also carry a message and a change digest. The write receipt and the HTTP
`Sparkles-Commit` header identify the commit. An ordinary update with no net
change returns the current head and consumes no sequence number.

A single writer per persistent store serializes ordinary commits through a checksummed write-ahead log. Concurrent readers each see one consistent snapshot. [The commit boundary](ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews) details write guards, dry-run previews and durability fences.

### Generations and compaction

A generation holds the immutable base indexes. Ordinary writes add a delta
backed by the write-ahead log. Compaction builds a replacement while writers
continue, then briefly takes the writer lock to catch up and switch generations.
A [bulk load](storage/README.md#transactions-and-durability) can build a generation
directly. A reader keeps its snapshot through either switch, and superseded
generations remain on disk until active readers and retention holds release them.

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

A named snapshot pins a commit. A branch starts at a readable commit and
accepts its own changes. For example, a curator could try the new attribution
on a branch while the main catalog still lists the original artist. Branches
share immutable base files and merge through a conflict-checked three-way merge.

The HTTP `at` parameter and CLI `--at` option select a readable state.

| Selector | Selected state |
|---|---|
| `commit:5` | The catalog at commit 5, while that commit remains readable. |
| `snapshot:before` | The pinned commit, even after compaction, until the pin expires or is removed. |
| `time:2026-09-30T14:03:11Z` | The latest commit at or before the specified UTC time. |

Without a pin or retention window, a generation switch can make older commits
unreadable. An HTTP request for expired history returns `410 History Gone`.
[Versioning and history](storage/versioning.md) explains retention and merges.

## Terms and indexes

Sparkles encodes the four terms of a quad as 64-bit IDs. Seven sorted orders
let the engine look up a range by the terms a query supplies. In the catalog
query, the graph, subject and predicate are known, so a graph-first index can
locate matching objects.

Two literals can represent the same number and still be different RDF terms.
Sparkles stores the canonical integer `"1"^^xsd:integer` inline. A vocabulary
entry preserves the leading zero in `"01"^^xsd:integer`. A numeric comparison
finds them equal, while SPARQL `sameTerm` returns false.

![Two spellings of the integer one get distinct term IDs, one inline and one pointing to the vocabulary](images/term-id-encoding.svg)

[Open the full-size encoding diagram](images/term-id-encoding.svg) or see the
[index layout](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays)
for tags, vocabulary domains and compression.

## Queries, reasoning and access views

The catalog query reads a single snapshot through the caller’s access view.
A reader without access to the catalog graph cannot see its attribution.
The [query planner](querying/README.md#planning-and-execution) uses statistics
to choose how to evaluate a query. The caller and result format help determine
whether the engine streams rows or collects them first.

### Derived indexes

A query can read a new commit before the reasoner has processed it. The table shows how search indexes and stored inferences relate to the snapshot a query reads.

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
| Eager execution | Collects tables by default for the local CLI text format, initial bindings and write transactions. | Bounded by per-query memory, row and time limits. |
| Streaming cursors | Automatic execution normally pulls batches regardless of estimated plan size. | With disk spill enabled, oversized sorts, groupings and joins spill to disk instead of failing. |
| Caller overrides | Clients can tighten query limits per request. | Callers can never raise limits above server-configured ceilings. |

[Query execution](ARCHITECTURE.md#query-execution-and-where-optimizations-live) covers join planning, eager tables, cursors and disk spill in detail.
