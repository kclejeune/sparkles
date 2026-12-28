# Protocol model checks

The three bounded TLA+ models check [WAL recovery](CommitRecovery.tla),
[overlapping group commits](GroupCommit.tla) and [backup collection](BackupGC.tla).
The [gate](../scripts/check-tla.py) runs each model and its seeded faults with
everystate and TLC. It checks the generated and distinct state counts and
search depth, then requires exit 12, the named invariant and the expected
counterexample from both checkers. Each Rust test records fresh observations
for `everystate conform`. The [trace checks](../scripts/check-tla-traces.py)
require each scenario's action sequence and terminal state before replay.
For each live trace the gate also checks that every shorter prefix and a
trace with a wrong terminal state fail those requirements.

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

[BackupGC.cfg](BackupGC.cfg) checks three content ids, one manifest per
address, zero grace, one writer, one reader and one collector. Content 2
has a second physical address, 4. The other two have one generation each.
A reader may keep a blob pinned after pruning. A writer can reuse an orphan
before the exclusive re-list or after a lease break. The sweep lease ages
in two ticks and can renew while live. `LiveChunks` requires every retained
or leased address to remain present.

`Retire` makes a permanent marker visible. `Admit` checks the lease after
that write. `Retry` models a successful mutation whose response was lost.
`Complete` applies the request again or completes the first attempt.
Both can run after lease loss. [StaleDelete.cfg](StaleDelete.cfg) skips the
admission check. [ReusePending.cfg](ReusePending.cfg) allows another writer
to reuse the target of a pending request.

`AdmitPublish` represents a durable claim and the final shared lease check.
`LoseWriter` removes the lease without cancelling the admitted PUT. `Acquire`
reads the claims and `Relist` checks visible manifests. `Publish` can run
between those scans or after deletion. [UnclaimedPublish.cfg](UnclaimedPublish.cfg)
makes the collector ignore the claim.

The repository bypasses its retry loop for public manifests. The cloud
transport shares one send permission across the HTTP client's attempts.
After an ambiguous error, the claim stays in place. The model allows
`Publish` to release it as soon as the PUT completes, which gives the
collector more freedom to delete. [RetriedPublish.cfg](RetriedPublish.cfg)
enables `RetryPublish`, which releases the claim on a successful retry.
After pruning and collection, `LatePublish` can then expose a missing blob.

The model assumes consistent listings and cooperating clients. Custom
stores and gateways must not replay manifest requests independently.
The model abstracts each delete request to one key and omits S3 retention
rules.

The [tests](../crates/sparkles-backup/tests/gc_lease.rs) observe the handoff
between locks and the start of the exclusive re-list. The checker infers the
candidate set. A control sweep confirms that both orphans are reclaimed.
`LostSweep` breaks the lease after the first deletion and reuses the second
key. `DelayedDelete` holds a request before the first mutation, breaks the
lease and publishes a replacement. Both the first attempt and its retry
must leave the replacement intact. `DelayedPublish` breaks the writer lease
after the store receives a manifest PUT. The sweep must keep its blob before
the request resumes. A separate test completes publication between the
claim LIST and GET to check the order of the two scans.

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
