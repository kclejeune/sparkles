---
description: Snapshot visibility, durable log records, online compaction and three-way merges preserve different versions of a dependency update.
---

# Snapshots, the write-ahead log and branches

A report reads the billing dependency twice while a writer migrates it to a token
vault. If the two reads belong to one snapshot, both see the same target. A separate
request can observe the new commit.

## Snapshot isolation

Multi-version concurrency control (MVCC) keeps versions available to readers while
a writer prepares the next state. Sparkles serializes writes and lets a reader pin
a snapshot. The following schedule uses illustrative commit numbers.

| Event | Original report | New read at head |
|---|---|---|
| The report opens at commit 8. | Ledger | Ledger |
| The writer stages the replacement. | Ledger | Ledger |
| The writer publishes commit 9. | Ledger | Token vault |
| The report releases its snapshot. | Finished | Token vault |

A snapshot prevents the report from combining the old and new dependency in one
execution. It gives a client no reservation on a later write. A client editing a
graph it read earlier can submit the commit ETag as a
[write precondition](../../storage/versioning.md#commits).

## The durability boundary

A persistent store must recover an acknowledged change even if the process stops
before the next base index build. A write-ahead log (WAL) records changes that
recovery can replay over the immutable base.

For an ordinary changed transaction the writer checks the candidate state, including
configured guards. It writes new terms and the log records, waits for durability,
publishes the snapshot and returns a receipt. Group commit lets several serialized
writes share a synchronization step. Only the durable prefix becomes visible.

A crash during an incomplete tail record leaves recovery with the preceding complete
records. Corruption inside the log causes a refusal because skipping a change could
invalidate later records. A crash after durability but before the reply can leave
the client uncertain even though recovery restores the write. An application can
check the postcondition before repeating a non-idempotent operation.

A large bulk rebuild follows a separate
[publication path](../../storage/README.md#transactions-and-durability). Sparkles
validates the replacement generation and switches the current generation atomically.

## Compaction and retained history

An ordinary read combines an immutable base with additions and deletions in a delta.
Compaction folds changes into a new base. If the build starts at commit 8 and commit
9 lands during the build, publication must account for the intervening change.
Sparkles catches up under the writer lock during the generation switch.

A reader using the old generation can finish there. Readers and named snapshots
can retain old files after the switch, so the disk may hold multiple generations.
A commit receipt alone does not pin the corresponding data. The
[retention policy](../../storage/versioning.md#time-travel-and-snapshots) determines
which historical states remain readable or reconstructable.

## Branches and three-way merges

A persistent branch shares immutable base files at the fork. Its writes accumulate
independently, giving copy-on-write behavior until compaction. A three-way merge
compares the common base with the target and source heads.

| Billing property | Base | Target | Source |
|---|---|---|---|
| Owner | Payments | Platform | Payments |
| Dependency | Ledger | Ledger | Token vault |

Under the default [merge rules](../../API.md#branches-and-merges), a cell consists
of a graph, subject and predicate. The two edits affect different cells. The merged
service belongs to Platform and depends on the vault. If the target also replaces
the ledger with a proxy, both sides changed the dependency cell to different sets
of objects. The default policy returns HTTP 409 and leaves the target unchanged.

A conflict-free merge can still violate a contract relating owners and dependencies.
The target's guards and protected branch checks evaluate the combined proposal before
publication.
