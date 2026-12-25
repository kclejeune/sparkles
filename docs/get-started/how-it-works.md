---
description: One page on how a Sparkles query and a write pass through access control, the engine, and versioned storage.
---

# Architecture overview

A query, a validation check, and a reasoning run stay consistent only when they read the
same graph state. Sparkles runs them in one process over one versioned store, so each
operation evaluates a known commit of the graph.

![Applications and the server use the same query engine over versioned RDF](../images/architecture-overview.svg)

## Datasets and commits

A dataset holds a default graph and any number of named graphs. Each write that changes a
dataset creates a new commit. Readers keep the commit they started with even while a writer
prepares the next one, and branches fork from any commit to isolate edits before merge.

## Write path

One writer at a time prepares a commit. Validation guards can reject non-conforming writes
before anything is recorded. A persistent store synchronizes its write-ahead log before
acknowledging the commit, and a dry-run preview executes the same pipeline without
advancing the branch head.

New quads land in a small delta overlay on top of compressed, sorted base indexes. Online
compaction folds the overlay into replacement base indexes in the background.

## Query path

The server translates caller credentials into an access view, and the engine enforces that
view across scans, search, and statistics. The planner selects a join order and streams
results where operators allow it. Memory budgets bound execution, and eligible operators
spill to disk when they reach their limit.

## Derived data

Inferred facts, full-text and vector indexes, and maintained views are derived from the
graph and can be rebuilt from it. Some update synchronously on commit while others catch up
asynchronously; each feature guide states which commit its results reflect.

## Next steps

- [Core concepts](../CONCEPTS.md) defines graphs, commits, generations, and budgets.
- [Architecture](../ARCHITECTURE.md) details crate boundaries, on-disk formats, and the executor.
- [Guides](../guides/README.md) apply these mechanisms to querying, reasoning, search, and AI.
