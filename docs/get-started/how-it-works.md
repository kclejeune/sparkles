---
description: How a Sparkles query and write pass through access control, the engine, and versioned storage.
---

# Architecture overview

A query, a validation check, and a reasoning run agree only when they evaluate the same
graph state. Sparkles executes them in one process over one versioned store, so each
operation sees a fixed commit. Storage, durability, and SPARQL execution are implemented.
Server tiering remains open, and some derived features remain partial (see the
[feature index](../FEATURES.md) and [known limitations](../guides-limitations.md)).

![Applications and the server use the same query engine over versioned RDF](../images/architecture-overview.svg)

## Commits, writes, and reads

A dataset holds a default graph and named graphs. Each accepted write that changes a
dataset creates a new commit, while a no-op write creates no commit and returns the current
head. Readers hold the commit they started with, and branches fork from any commit to
isolate edits before merge.

```mermaid
flowchart TD
    w["Write request"] --> guard["Single writer + validation guards"]
    guard -->|"dry run"| prev["Return preview (no commit)"]
    guard -->|"reject"| abort["Keep prior head"]
    guard -->|"accepted change"| wal["Sync WAL + append delta overlay"]
    wal --> head["Advance branch head"]
    head -.->|"background"| compact["Compact into new base generation"]
    r["Query / read"] --> view["Apply caller access view"]
    view --> snap["Pin commit snapshot"]
    snap --> exec["Plan, stream, enforce memory + spill"]
```

A persistent store synchronizes its write-ahead log before acknowledging a commit.
Background compaction folds the small delta overlay into compressed, sorted base indexes
without blocking concurrent readers. On the read side, the planner chooses a join order,
streams eligible operators, and spills to disk when an operator hits its memory budget.

## Derived data

Inferred facts, full-text and vector indexes, and maintained views derive from the graph and
can be rebuilt from it. Some update synchronously on commit while others catch up
asynchronously; each feature guide states which commit its results reflect.

## Next steps

- [Core concepts](../CONCEPTS.md) defines graphs, commits, generations, and budgets.
- [Architecture](../ARCHITECTURE.md) details crate boundaries, on-disk formats, and the executor.
- [Guides](../guides/README.md) apply these mechanisms to querying, reasoning, search, and AI.
