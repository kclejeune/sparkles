---
description: One page on how a Sparkles query and a write pass through access control, the engine and versioned storage.
---

# Architecture overview

A query, a validation and a reasoning run are useful together only if they see the same
data. Sparkles runs them in one process over one versioned store, so each works on a known
commit of the graph.

![Applications and the server use the same query engine over versioned RDF](../images/architecture-overview.svg)

## Datasets and commits

A dataset holds a default graph and any number of named graphs. Each write that changes it
adds a commit. A reader keeps the commit it started with, even while a writer adds the
next one. Branches start from a commit and can be merged later.

## Write path

One writer at a time prepares a commit. Validation rules can refuse it at this point. A
persistent store synchronizes its write-ahead log before it acknowledges the commit. A
preview follows the same path and stops before the commit.

New data goes into a small overlay on top of compressed, sorted indexes. Compaction folds
the overlay into new indexes in the background.

## Query path

The server turns the caller's credentials into a view of the data, and the engine enforces
that view. The planner then picks a join order and streams results where the operators
allow it. Memory budgets bound the work, and some operators can continue on disk.

## Derived data

Inferred facts, text and vector indexes and maintained views are built from the graph and
can be rebuilt from it. Some of them update with each commit and others catch up shortly
after, so their guides say which commit a result reflects.

## Next steps

- [Core concepts](../CONCEPTS.md) defines graphs, commits, generations and budgets.
- [Architecture](../ARCHITECTURE.md) describes the crates, storage format and executor.
- [The guides](../guides/README.md) put these parts to work.
