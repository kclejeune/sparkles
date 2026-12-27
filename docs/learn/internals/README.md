---
description: Index scans, snapshot transactions and maintained views explain how a dependency change reaches authorized readers.
---

# Storage internals, transactions and governance

Billing replaces its ledger dependency while a report is running. The report needs a
consistent graph, the writer needs a durable commit and the next reader needs a result
that reflects both the change and the reader's access.

## A query across a commit

The [migration](../sparql.md#updates-and-historical-snapshots) changes two triples.
One reader can finish on the old dependency while another starts on the new one.
A dashboard maintained from the same graph may publish on a separate schedule.
Explaining a discrepancy requires the revision and the evidence behind each result.

## Chapter sections

1. [Indexes and query execution](indexing-and-query-execution.md) follows a dependency
   lookup from RDF terms to sorted ranges and joins.
2. [Snapshots, the write-ahead log and branches](mvcc-wal-and-branches.md) traces a
   replacement through commit, recovery, compaction and merge.
3. [Incremental views and access control](incremental-views-and-access-control.md)
   derives the change to an answer as independent sources withdraw their support.

The [architecture guide](../../ARCHITECTURE.md) relates these mechanisms to the
engine, server and bindings.
