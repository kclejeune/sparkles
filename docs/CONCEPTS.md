---
description: Datasets, terms, commits, generations, snapshots, branches, derived indexes and query budgets, and how they fit together in Sparkles.
---

# Core concepts

Sparkles follows Apache Jena's dataset model and Fuseki's operational model, and stores
data in QLever-style immutable indexes with a transactional overlay. A handful of concepts
explain most of its behaviour. [Architecture](ARCHITECTURE.md) describes each one in depth.

## Datasets and graphs

A dataset is an RDF dataset in the SPARQL sense, with one default graph and any number of
named graphs, stored as quads. A server hosts several named datasets, each at `/{name}`
with Fuseki's endpoints beneath it. An embedded application opens one dataset with
`Dataset::open` or several through a `Catalog`. Each persistent dataset has a durable UUID
and lives in its own directory, which holds a process lock while it is open.

Jena's special graph names keep their meaning. `urn:x-arq:DefaultGraph` names the stored
default graph, and `urn:x-arq:UnionGraph` names the union of the named graphs.

## Terms and exact identity

Every RDF term maps to a 64-bit ID. Canonical lexical forms of integers, decimals, doubles,
booleans and dates are stored inline in the ID, and every other term lives in a sorted
vocabulary. Sparkles keeps RDF term identity exact, so `"01"^^xsd:integer` and
`"1"^^xsd:integer` remain different terms while still comparing equal as numbers. This
matches Jena and departs from QLever's lossy inlining.

## Commits and receipts

Every write that changes data produces a commit with a gap-free sequence number, a
timestamp, net counts and an optional message and change digest. The write returns a
receipt, and HTTP responses carry the commit in the `Sparkles-Commit` header. A write with
no net change returns the unchanged head without allocating a commit. Readers see a
consistent MVCC snapshot, and a single writer serializes commits through a checksummed
write-ahead log. [The commit boundary](ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)
covers write guards, previews and durability.

## Generations, deltas and compaction

Indexes live in an immutable generation (`gen-NNNN`) of seven sorted, compressed
permutations. Ordinary writes go to an in-memory delta backed by the write-ahead log.
Compaction builds a new generation from a snapshot while writes continue and switches to
it atomically. Servers compact automatically when the delta passes thresholds of size,
share of the base index or age. Large loads skip the delta and build a new generation
directly. [Storage](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays)
describes the permutations and the vocabulary.

## History, snapshots and branches

Every commit since the last compaction is readable through the `at` selector, as
`commit:42`, `time:2026-09-30T14:03:11Z` or `snapshot:NAME`. Named snapshots and retention
windows keep older generations readable. Branches fork from any readable commit, share
index files with their parent until they compact, and merge back through conflict-checked
three-way merges. [Versioning and history](storage/README.md#versioning-and-history)
covers these in detail.

## Derived indexes

Full-text, vector and spatial indexes, materialized inferences and incremental views are
derived from the quads and maintained after commits. They are configured per dataset and
stay consistent with the snapshot a query reads.
[Derived data](ARCHITECTURE.md#derived-data-search-schema-and-inference) explains how each
one follows the commits.

## Execution modes and budgets

Queries plan once and run either eagerly, materializing columnar tables, or through
streaming cursors that pull bounded batches. Automatic execution, the default over HTTP
and in the CLI, streams large scans and groupings and runs small plans eagerly. Every
query runs under memory, row and time budgets, and with disk spill enabled, large sorts,
groupings and joins write their excess to disk instead of failing. A caller may tighten
but never raise the server's limits.
[Query execution](ARCHITECTURE.md#query-execution-and-where-optimizations-live) explains
planning, eager tables and cursors.
