# Protocol model checks

The three bounded TLA+ models check [WAL recovery](CommitRecovery.tla),
[overlapping group commits](GroupCommit.tla) and [backup collection](BackupGC.tla).
The [gate](../scripts/check-tla.py) runs each model and a seeded fault with
everystate and TLC. It checks the generated and distinct state counts and
search depth, then requires exit 12, the named invariant and the expected
counterexample from both checkers. Each Rust test records fresh observations
for `everystate conform`. Missing traces fail the gate.

## Running the gate

Install [everystate](https://github.com/mattzcarey/everystate) 0.4.13 and
download `tla2tools.jar` from the [official v1.7.4 release](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4).
The script checks the jar digest for TLC 2.19. Set `TLA2TOOLS` to the jar
path or place it at `.artifacts/tla2tools.jar`. The task prints the directory
under `.artifacts` that holds the checker logs and JSONL files.

```sh
mbx install --locked --version 0.4.13 everystate
mise run test:tla
```

## Overlapping group commits

[GroupCommit.cfg](GroupCommit.cfg) bounds the [coordinator](../crates/sparkles-core/src/store/group.rs)
at four unique tickets and one crash. A leader seals the queued prefix.
The next leader can write and sync while the first publishes. A handoff
waits for the prior publisher's last ticket. A short write or sync error
poisons the queue and revokes the failed batch and later waiters. The
earlier publisher can still finish.

`TicketSafety` requires every successful ticket to belong to the visible,
durable prefix and excludes refused tickets. `IntactPrefix` and `Preserved`
check payload order and preservation across a crash. A complete unacknowledged
suffix can survive. The WAL represents complete transactions with their
required side data. The recovery pilot below separates the files.
[FailedTicket.cfg](FailedTicket.cfg) wrongly acknowledges a failed second
fence after the first publisher finishes.

The [test](../crates/sparkles-core/tests/wal_mvcc_model_check/group_commit.rs)
pauses the first publisher before its snapshot, then queues two writers.
It observes the WAL, fence completion, publication and ticket notifications
and checks each caller's result. It reopens copies after success, a short
write and a failed sync with and without the dirty suffix. Each recovered
quad set, catalog and digest chain must match the surviving transactions.

## Backup collection

[BackupGC.cfg](BackupGC.cfg) checks three content addresses with one
manifest per address, zero grace, one writer, one reader and one collector.
A reader may keep a blob pinned after pruning. A writer may reuse an orphan
before the exclusive re-list or after a lease break. The sweep lease ages
in two ticks and can renew while live. `LiveChunks` requires every retained
or leased address to remain present. [StaleDelete.cfg](StaleDelete.cfg)
lets an expired collector delete an orphan that another writer has claimed.

The [test](../crates/sparkles-backup/tests/gc_lease.rs) prunes two manifests,
pauses the delete stream after its first key, breaks the lease and publishes
a replacement that uses the second key. The sweep must refuse the next
delete and leave both retained blobs intact. The model treats a lease check
and one backend request as a single step. It excludes a backend completing
an already admitted request after ownership changes, versioned deletion
and writers that bypass repository locks.

## Buffered WAL recovery

[CommitRecovery.cfg](CommitRecovery.cfg) allows four write attempts, with
one or two transactions per fence. A crash can interrupt any normal step,
including the interval between publications in a group. Recovery is atomic.
Crashes can recur and writes can resume until the attempt bound is reached.
Each attempt has a fresh payload ID even when it reuses a rolled-back sequence
number. Genesis is the empty sequence.

The WAL payloads, complete commit markers and annotation digests have
separate sequences. A crash preserves the fenced prefix. Beyond it, markers
and annotations can survive independently, and the WAL may end in a payload
with a torn marker. The catalog can lose any suffix. Recovery accepts exactly
the common complete prefix and rebuilds missing catalog entries.

- `Acknowledged` checks that every completed recovery and every return to
  the ready state retains the acknowledged payloads in order.
- `IntactPrefix` checks sequence numbers, catalog order, the publication
  fence and digest links. Each symbolic digest extends its stored parent
  with the new payload ID. The oracle compares it with the whole WAL prefix.
- `MonotonicRecovery` checks that publication and acknowledgement never
  retreat or change an earlier payload. It checks each recovered position
  against the markers and annotations present at the crash.

The fault adds `AckBeforeSync`. After `Write`, the client receives success
for payload 1. A crash loses the dirty write and `Recover` exposes an empty
prefix. The real configuration disables only that action.

The model assumes intact fenced bytes, available vocabulary and valid
checksums on complete frames. It abstracts each payload as one transaction,
serializes groups and omits direct I/O, compaction and crashes inside
recovery. The [Rust WAL suite](../crates/sparkles-core/tests/wal_mvcc_model_check.rs)
separately exercises cross-file damage, byte cuts and corruption refusal.

### Live observations

The [integration test](../crates/sparkles-core/tests/wal_mvcc_model_check/commit_recovery.rs)
runs two buffered commits with two quads each. Its failpoints capture the WAL
before sync, the completed fence, the catalog append and snapshot publication.
The returned receipt supplies the acknowledgement. The test reopens copies
from these boundaries and compares the full quad set, consecutive catalog
and recomputed F06 digests with the submitted transactions.

The two pre-sync images combine the captured WAL with complete side files.
They differ by the final byte of the second marker. The complete image rolls
forward and the torn image rolls back. The other four images must retain
both commits. Each trace stops the original execution at its cut, followed
by `Crash` and the observed `Recover`.

Each JSON line names one action and the observed subset of its resulting
state. For example, the first WAL write emits
`{"action":"Write","state":{"seals":[1]}}`. The checker infers the initial
state and unobserved variables. No intermediate actions are hidden.
To check the images and JSONL schema without installing everystate, run
`mbx test -p sparkles-core --features failpoints --test wal_mvcc_model_check -- commit_recovery::live_commit_recovery --exact`.
Setting `SPARKLES_TLA_TRACE_DIR` to an existing absolute directory also saves
the six files. Replay one with
`everystate conform -behavior -trace "$SPARKLES_TLA_TRACE_DIR/Torn.jsonl" formal/CommitRecovery.tla`.
