# Commit acknowledgement and recovery

[CommitRecovery.tla](CommitRecovery.tla) checks the buffered WAL commit path in
[sparkles-core](../crates/sparkles-core/src/store/group.rs) and its
[publication order](../crates/sparkles-core/src/store/publish.rs). The model and
both configurations use standard TLA+ and TLC configuration syntax.

## Run the gate

Install [everystate](https://github.com/mattzcarey/everystate) at the version
checked by the [verification script](../scripts/verify-tla.sh). Run the task
from the repository root.

```sh
mbx install --locked --version 0.4.13 everystate
mise run test:tla
```

The task prints the directory under `.artifacts` that holds its results. It
requires the normal model to pass and [EarlyAck.cfg](EarlyAck.cfg) to fail
with exit 12, the `Acknowledged` invariant and the expected counterexample.
Then it runs the Rust test and checks each new trace with `everystate conform`.
A missing checker, a missing trace or a different failure fails the task.

For an independent check, run TLC from the [TLA+ tools release](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4)
with `TLA2TOOLS` set to the absolute path of its `tla2tools.jar`. The fault
configuration should exit with status 12.

```sh
mkdir -p .artifacts
cd formal
java -cp "$TLA2TOOLS" tlc2.TLC -metadir ../.artifacts/tlc-real CommitRecovery
java -cp "$TLA2TOOLS" tlc2.TLC -metadir ../.artifacts/tlc-fault -config EarlyAck.cfg CommitRecovery
```

## What the model checks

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

## Live observations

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
