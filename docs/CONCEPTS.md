---
description: Datasets, 64-bit term IDs, commits, index generations, snapshots, branches, derived indexes and query budgets in Sparkles.
---

# Core concepts

Sparkles pairs Apache Jena's dataset model and Fuseki's HTTP interface with QLever-style
immutable indexes and a transactional overlay. This page introduces each primitive in a
few paragraphs and links to the guide that covers it in depth.
[Architecture](ARCHITECTURE.md) explains how the pieces are built.

## Datasets and graphs

A dataset stores quads in one default graph and any number of named graphs, following the
SPARQL dataset model. A server hosts one or more named datasets and mounts each at
`/{name}` with Fuseki's endpoints beneath it. An embedded application opens one dataset
with `Dataset::open`, or several through a `Catalog`.

Each persistent dataset has a durable UUID and its own directory, which holds a process
lock while the dataset is open. Jena's special graph names keep their meaning.
`urn:x-arq:DefaultGraph` names the stored default graph, and `urn:x-arq:UnionGraph` names
the union of the named graphs.

## Terms and indexes

Every RDF term maps to a 64-bit ID, and every quad becomes four IDs. The indexes store
those IDs in seven sorted, compressed permutations, so any triple pattern can be answered
by a range scan of the permutation whose order matches its bound positions.

```mermaid
flowchart TB
    term["RDF term"] --> canonical{"Canonical literal that fits?"}
    canonical -->|"yes"| inline["Inline ID · 4-bit tag, 60-bit value"]
    canonical -->|"no"| vocab["Vocabulary ID · sorted dictionary"]
    inline --> quad["Quad of four IDs"]
    vocab --> quad
    quad --> perms
    subgraph perms["Seven permutations"]
        direction LR
        spo["SPO"] ~~~ sop["SOP"] ~~~ pso["PSO"] ~~~ pos["POS"]
        osp["OSP"] ~~~ ops["OPS"] ~~~ gspo["GSPO"]
    end
```

**Some literals live inside the ID.** An integer, decimal, double, boolean or date is
stored inline only when its lexical form is canonical and both that spelling and its value
fit the ID's 60-bit payload without loss. An integer inlines only within the signed 60-bit
range, so the canonical `"1152921504606846976"^^xsd:integer` (2^60) goes to the
vocabulary. Every other term lives in a sorted vocabulary.

**Term identity stays exact.** `"01"^^xsd:integer` and `"1"^^xsd:integer` remain
different terms while still comparing equal as numbers. This matches Jena and departs from
QLever's lossy inlining.

[Storage](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays) goes
deeper into the permutations and the vocabulary.

## Writes, snapshots and history

Writes land in a small delta on top of an immutable index generation. Readers always see
one consistent snapshot, and compaction folds the delta into a new generation without
stopping writers.

```mermaid
flowchart TB
    write["Write"] --> wal["Checksummed WAL commit"]
    wal --> delta["Delta over the generation"]
    delta --> snapshot["Published MVCC snapshot"]
    snapshot --> readers["Readers"]
    bulk["Large load"] --> newgen["New generation"]
    delta --> compact["Compaction"]
    compact --> newgen
    newgen --> snapshot
    snapshot --> fork["Branch from a readable commit"]
    fork --> merge["Conflict-checked three-way merge"]
```

### Commits and receipts

Every write that changes data produces a commit with a gap-free sequence number, a
timestamp, net counts and an optional message and change digest. The write returns a
receipt, and HTTP responses carry the commit in the `Sparkles-Commit` header. A write with
no net change returns the unchanged head without allocating a commit.

Readers see a consistent MVCC snapshot, and a single writer serializes commits through a
checksummed write-ahead log.
[The commit boundary](ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)
covers write guards, previews and durability.

### Generations and compaction

Indexes live in an immutable generation (`gen-NNNN`) of seven sorted, compressed
permutations. Ordinary writes go to an in-memory delta backed by the write-ahead log.
Compaction builds a new generation from a snapshot while writes continue and switches to
it atomically. Servers compact automatically when the delta passes thresholds of size,
share of the base index or age. Large loads skip the delta and build a new generation
directly.

### History and branches

The `at` selector reads an earlier commit, as `commit:42`, `time:2026-09-30T14:03:11Z` or
`snapshot:NAME`. A commit is readable while a retained generation can reconstruct it from
its base index and write-ahead log.

With no named snapshots and retention off, only the current generation is retained, so the
readable commits are those since the last compaction or bulk commit. Either one starts a
new generation and moves that boundary, and a commit before it returns `410 History Gone`.
Named snapshots and retention windows keep older generations, and the commits they hold,
readable.

Branches fork from any readable commit, share index files with their parent until they
compact, and merge back through conflict-checked three-way merges.
[Versioning and history](storage/README.md#versioning-and-history) goes deeper into
selectors, retention and merges.

## Queries, reasoning and access views

A query reads one snapshot through the caller's access view, plans once, and runs under
budgets. Derived indexes and stored inferences join the plan where they can answer.

```mermaid
flowchart TB
    sparql["SPARQL query"] --> snap["One snapshot of the quads"]
    snap --> access["Caller's access view"]
    access --> planner["Planner · statistics, join order"]
    derived["Text, vector, spatial indexes"] --> planner
    inferred["Stored inferences"] --> planner
    planner --> exec{"Execution mode"}
    exec -->|"small plan"| eager["Eager · columnar tables"]
    exec -->|"large scan or grouping"| cursor["Streaming cursor · batches"]
    eager --> results["Results under budgets"]
    cursor --> results
```

### Derived indexes

Full-text, vector and spatial indexes, materialized inferences and incremental views are
derived from the quads and maintained after commits. They are configured per dataset, and
each facility has its own freshness rule. Three guarantees differ and are worth keeping
apart.

**Index answers follow the query's snapshot.** A query reads one snapshot of the quads,
and when the full-text, vector and spatial indexes can answer it, they answer for that
snapshot.

**Full-text search is not available at every readable commit.** A retained commit in the
live generation is searchable within the adjustment budget, and a commit in an older
generation only through a named snapshot created with `text: true`, as
[full-text search](search/README.md#full-text-search) describes.

**Stored inferences can lag the data.** Materialized inferences are the stored results of
the last reasoning run. After a supporting triple is deleted, a query can still read the
old entailment until reasoning runs again, by hand or through automatic reasoning.
Sparkles reports this rather than hiding it. A query or validation that reads stale
inferences carries a `Sparkles-Inferences` header such as `stale; commits-since=3`,
computed for the commit the query reads. `GET /$/reason/{ds}` reports the status of the
live dataset at its head, so a query at an older commit can carry a stale header while the
endpoint reports the head as fresh.

[Derived data](ARCHITECTURE.md#derived-data-search-schema-and-inference) goes deeper into
how each index follows the commits, and [reasoning](reasoning/README.md) covers the
reasoners themselves.

### Access views

With authentication on, grants can restrict a caller to selected graphs and protections
can hide individual triples. Every read path, including search and statistics, runs
against that filtered view, and writes outside it fail before they commit.
[Access control](server/README.md#access-control-and-security) covers grants and
protections.

### Execution modes and budgets

Queries plan once and run either eagerly, materializing columnar tables, or through
streaming cursors that pull bounded batches. Automatic execution, the default over HTTP
and in the CLI, streams large scans and groupings and runs small plans eagerly.

Every query runs under memory, row and time budgets. With disk spill enabled, large sorts,
groupings and joins write their excess to disk instead of failing. A caller may tighten
but never raise the server's limits.
[Query execution](ARCHITECTURE.md#query-execution-and-where-optimizations-live) goes
deeper into planning, eager tables and cursors.
