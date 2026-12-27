---
description: Snapshot visibility, durable log records, online compaction and three-way merges preserve different versions of a dependency update.
---

# Snapshots, the write-ahead log and branches

A report reads the billing dependency twice while a writer migrates it to a token vault.
When both reads run inside one snapshot, they observe the same dependency target, while a
later request observes the new commit.

## Snapshot isolation

Multi-version concurrency control (MVCC) keeps older versions readable while a single
serialized writer prepares the next state. The schedule below uses illustrative commit
numbers to show how a pinned snapshot isolates an in-flight report.

| Event | Original report | New read at head |
|---|---|---|
| The report opens at commit 8. | Ledger | Ledger |
| The writer stages the replacement. | Ledger | Ledger |
| The writer publishes commit 9. | Ledger | Token vault |
| The report releases its snapshot. | Finished | Token vault |

A snapshot stops the report from mixing pre- and post-migration edges inside one query,
yet it grants no lock on a future write. A client updating a graph it read earlier submits
the read's commit ETag as a [write precondition](../../storage/versioning.md#commits) to
detect intervening commits.

## The durability boundary

A persistent store must recover every acknowledged write even if the process stops before
the next base index build, so a write-ahead log (WAL) records committed deltas that
recovery replays over the immutable base.

For an ordinary write transaction, the writer validates the candidate state against
configured guards, appends new terms and WAL records, waits for durability sync, publishes
the new snapshot and returns a receipt. Group commit amortizes the sync across concurrent
serialized writes, while keeping only the durable prefix visible.

If a crash truncates a trailing record, recovery replays the preceding complete records
and stops cleanly. Corruption earlier in the log forces a refusal, because skipping a
mid-log record could corrupt dependent later changes. A crash after durability sync but
before the HTTP reply leaves the client uncertain even though recovery restores the write,
so callers verify the postcondition before retrying non-idempotent updates.

A large bulk rebuild takes a separate
[publication path](../../storage/README.md#transactions-and-durability) that validates the
replacement generation before switching the active generation atomically.

## Compaction and retained history

An ordinary read merges an immutable base generation with additions and deletions in a
write delta, and compaction periodically folds that delta into a fresh base. If compaction
starts at commit 8 and commit 9 lands during the build, Sparkles catches up under the
writer lock at generation switch so no committed write is lost.

Readers pinned to the older generation continue uninterrupted, and active readers or named
snapshots can keep old generation files alive on disk after the switch. Because a commit
receipt alone does not pin storage files, the
[retention policy](../../storage/versioning.md#time-travel-and-snapshots) governs which
historical revisions remain readable or reconstructable.

## Branches and three-way merges

A persistent branch forks zero-copy by sharing immutable base files with its parent,
accumulating isolated writes until compaction. Merging a source branch back into a target
runs a three-way comparison against their common base.

| Billing property | Base | Target | Source |
|---|---|---|---|
| Owner | Payments | Platform | Payments |
| Dependency | Ledger | Ledger | Token vault |

Under the default [merge rules](../../API.md#branches-and-merges), the conflict unit is a
cell identified by graph, subject and predicate. Here the two edits touch different cells,
so the merged service belongs to Platform and depends on the token vault. If the target
instead also replaced the ledger with a proxy, both branches modified the same dependency
cell to distinct object sets, and the default policy returns HTTP 409 without modifying
the target.

Even a conflict-free merge can violate a cross-field contract relating owners and
dependencies, so the target's write guards and protected branch checks validate the
combined candidate before publication.
