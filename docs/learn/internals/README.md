---
description: Index scans, snapshot transactions and maintained views explain how a dependency change reaches authorized readers.
---

# Storage internals, transactions and governance

Billing replaces its ledger dependency while a report is running. The report needs a
consistent graph, the writer needs a durable commit and the next reader needs a result
that reflects both the change and the reader's access.

## A query across a commit

The [migration](../sparql.md#updates-and-historical-snapshots) updates two triples in one
commit, so an in-flight report can finish on the old dependency while a new query opens on
the replacement. A dashboard maintained from the same graph may also refresh on its own
schedule, making commit revisions and provenance necessary to explain any discrepancy.

## Chapter sections

1. [Indexes and query execution](indexing-and-query-execution.md) follows a dependency
   lookup from RDF terms to sorted ranges and joins.
2. [Snapshots, the write-ahead log and branches](mvcc-wal-and-branches.md) traces a
   replacement through commit, recovery, compaction and merge.
3. [Incremental views and access control](incremental-views-and-access-control.md)
   derives the change to an answer as independent sources withdraw their support.

The [architecture guide](../../ARCHITECTURE.md) relates these mechanisms to the
engine, server and bindings.
