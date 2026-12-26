# X16: Storage consolidation

> Phases 1 through 5, the unified WAL commit path of Phase 6, and items 846, 1062 and
> 1152 have shipped.
>
> [Roadmap item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) tracks the remaining work. The [Phase 6 outcome](#phase-6-outcome)
> records the Intel writes verification.
> The later candidate phases get their numbers when their prerequisites land.

The design covers a first-release format cutoff, budgeted readers through one Control
trait, a shared commit publish tail, one load plan, partitioned vocabularies with
per-range generations, and the remaining replica, clone and format-policy work.

## Problem and goal

The workspace has not had a release, yet the store reads every pre-release form of its
files. The registry in `crates/sparkles-core/src/formats.rs` records the following
readable windows. The generation index reads formats 2, 3 and 4 and writes 3 or
4, where format 2 is the unsegmented layout and format 3 is format 4 without a `features`
list. The write-ahead log reads versions 0, 1 and 2. Version 0 is headerless and carries
the `walStrictFrom` and `Framing::Mixed` machinery that tells a legacy commit from a torn
one, and versions 1 and 2 are both current, since a store without configuration history
writes version 1 and an activated store writes version 2. `delta.vocab` reads versions 1
and 2, and the one registered `migrate::STEPS` entry rewrites version 1. `dataset.json`
admits readers 1 to 8. `commit.json` and `link.json` read formats 1 and 2, and both
formats are current, since format 2 of `commit.json` belongs to activated stores and
format 2 of `link.json` to branches with a base overlay. Backup key slots read formats 1
and 2. The sparse vocabulary index `vocab.idx` is written by every build but remains
optional on read, and `add_vocab_index` writes it for a generation an older build left
without one. About 124 lines in the WAL, replay, history, backup and commit modules
branch on legacy framing alone.

About 114 readers exist as twins of an ordinary reader in `_limited`, `_controlled`,
`_checked`, `_prepared` and read-only forms, so every reader fix is made more than once.
They split into 42 in the history and changelog stacks, of which `history_limited.rs`,
`changelog/readonly.rs` and `branching/readonly.rs` hold 3,753 lines of mirrors, 37 in
the vocabulary scanners, 13 in the cold open and commit readers, 8 in the index readers,
6 in WAL replay and 8 elsewhere. Four carriers express the budget, `ReadLimit`,
`ColdBudget`, `Preparation` and ad hoc reserve closures. `ReadLimit` checks cancellation
and the deadline on every call and its memory cap only when one is set, so an unlimited
read still pays the runtime test of `memory`. The 92 `|| Ok(())` closures that stand for
no control are generic and do compile away where the callee is generic, but each one is
a second call site to keep in step with the controlled one. Two readers,
`snapshot_at_inner` and `WalCursor::next_inner`, fork at run time on whether a limit is
present, the first in fifteen places. The only form that removes the control at
monomorphization is the `Meter` trait of `store/keyset.rs`, whose `()` implementation
compiles to nothing.

Three publish paths and a compaction writer encode WAL records and build the snapshot.
The serial path `WriteTxn::publish_log`, the group path `publish_grouped`, `write_prefix`
and `publish_group_prefix`, the bulk path `rebuild_locked` and the compaction writer
`CatchUp::apply` with `compact_inner` each carry the work. The record encoder loop is
copied three times, in `store.rs`, `group.rs` and `compaction.rs`, and the 17-field
`Snapshot` is written as a full literal in 12 places and as a struct update in 7 more.
The copies have drifted. The serial path tells the write guard about a commit after it
publishes the snapshot and the group path before, and only the serial path forgets
annotations and remembers past heads, which the group path can omit only because it never
serves an in-memory store.

Four rules decide bulk loading, all keyed on `StoreOptions::bulk_threshold` of 250,000
quads. `load_with` builds when the write is not restricted to some graphs, the sources
are not small readers, and the store is empty or the estimate exceeds the threshold.
`replace_with` builds when the write is unrestricted and the estimate or the stream
length exceeds the threshold, with no empty-store case. `WriteTxn::insert_bulk` stages a
rebuild when the batch reaches the threshold and the transaction has neither triple-level
write protections to check nor a managed admission, and `patch_apply` repeats that rule
for a patch of additions with no deletion. SPARQL `LOAD` never builds. A compaction
rewrites only the touched blocks when the delta adds no term and copies the rest, but it
still writes a whole generation, and a delta with new terms forces a full build.

The goal is one implementation per reader, one commit publish path, one load plan and a
storage layout whose maintenance cost follows the size of a change.

## Scope

The format cutoff comes first, because it removes the legacy readers that the Control
trait would otherwise have to unify. The budgeted readers start with the history, WAL and
changelog stacks and then move to the vocabulary scanners under the instruction-count
screen of item 473. The shared publish tail has two halves. The short-term half, item
484, extracts the WAL encoder, a snapshot builder and the shared tail now. The long-term
half, item 833, makes a group of one the ordinary commit, since items 446 and 447 have
landed and the leader already writes through the direct handles. Partitioned
vocabularies and per-range generations follow item 14's per-block located deltas.

The tiered segments of [X17](../X17-tiered-segments/README.md) and the fragment
composition of [X18](../X18-fragment-composition/README.md) build on this layout.

## Plan

The phases below are in dependency order. Each names its roadmap item, the files it
changes, its format decisions, its gates and whether it is routine or needs engineering
judgment in the sense of the agent guidance. The [parallelism](#parallelism) section says
which phases run at the same time.

### Phase 1. First-release format cutoff (item 479)

The cutoff removes every reader of a form that no current writer produces, and keeps
every form that a current writer still produces, with two exceptions that mark the cutoff
itself, the dataset file's `format` and the index format. It does not wait for item 343,
as [decision 2](#decisions) records.

The table gives each kind's decision. Every refusal goes through `FileKind::refuse`, which
already names `sparkles dump` from the release that wrote the file and `sparkles load`.
The forms that stay are the ones that `wal::version_for`, `gen_commit_bytes_for` and the
branch creation of `branching.rs` choose between today, so the cutoff changes no log,
commit or link writer. It changes two writers, both to mark the cutoff itself. The
dataset file gains `format` 2 and the index gains format 5.

| Kind | Today | After the cutoff | How |
|---|---|---|---|
| `index` | It reads 2, 3 and 4, and writes 3 without features and 4 with them. | It reads and writes 5. Format 5 is format 4 with the `features` list always present and `vocab.idx` required. | Drop the format 2 unsegmented layout from the open paths of `index.rs` and `cold.rs`, and `PLAIN_FORMAT_VERSION` from `builder.rs`. Add format 5 to `READABLE_INDEX_FORMATS` alone and move `builder::FORMAT_VERSION` to it. The tests keep the whole-column writer as a reference decoder for the segmented one, and item 847 removes the `Option` around `Segments`. |
| `vocab-index` | Every build writes `vocab.idx`, but a reader opens a generation without one, and `add_vocab_index` writes it for a generation an older build left bare. | Index format 5 requires it, and a format 5 generation without one, or whose index does not describe its vocabulary's block offsets, is corrupt. The open compares the first and last offsets and `check` every entry's offset and key, and item 848 measures a full key check at open. | Require the file in `Vocab::open_codec` and `open_controlled`, delete `add_vocab_index`, and add a refusal test for a format 4 generation and a corruption test for a format 5 generation without the file. The `sparse` field stays optional for empty vocabularies and reads whose budget cannot hold the index. Item 847 tracks making the index structures required. |
| `wal` | It reads 0, 1 and 2. A plain store writes 1 and an activated store writes 2. | It reads 1 and 2 and writes them as today. | Delete `Framing::Mixed`, `fold_legacy`, `walStrictFrom` in `commit.json`, the headerless branches of `WalCursor`, `WalIndex::scan`, `apply_backward`, `probe.rs`, `history_limited.rs`, `backup.rs` and `diff.rs`. |
| `delta-vocab` | It reads 1 and 2, with a `migrate` step from 1. | It reads and writes 2. | Delete `convert_legacy_file`, the step and the legacy parser of `vocab/delta.rs`. |
| `dataset` | It reads `format` 1 with readers 1 to 8. A new plain store writes reader 5 and an activated store reader 8. | It reads and writes `format` 2 with readers 5 to 8, and `minimumReader` keeps its meaning. | Write `format` 2 from both dataset writers, `dataset_file_bytes` and `clone_dataset_file_bytes`, which `Store::clone_to` uses, refuse `format` 1 with the dump-and-reload message in `check_dataset_value`, and delete the branches that handle readers below 5, which are a dataset without branches, relinked generations, framed deltas or log headers. The branches for `managed.json` and `holds.json` stay, since a plain store still lacks both. |
| `generation-commit` and `link` | They read 1 and 2. A plain store writes `commit.json` 1 and an activated store 2, and a branch writes `link.json` 1 without an overlay and 2 with one. | They stay as they are. | Both forms are current, so nothing is removed. |
| `backup-slots` | It reads 1 and 2 and writes 2. | It reads and writes 2. | Pre-release repositories follow the same window as databases. |
| Derived kinds | `view-state` and `internal-circuit-state` read several versions. | They stay as they are. | A derived file never needs a cutoff, since an unread version is rebuilt. |

The cutoff marker is therefore `format` 2 of `dataset.json`, which every store of the
first release writes, and not `minimumReader`, because a plain store writes reader 5 and
`managed_history::activation_recorded` reads a reader of 8 or more as a recorded
activation, except reader 9, which the durable job ledger explains and which an
interrupted enablement of jobs can leave alone, so reader 9 never proves an activation
and only the history directory and the registry do.
The reader stays what it is, a capability requirement that activation, jobs and the
managed and held files raise. The private import transport of
`store/backup/transport.rs`, which no production path wires and whose staged destination
has no store constructor, writes `minimumReader` one above the current `DATASET_READER`
for an imported destination, through the named constant `IMPORTED_DESTINATION_READER`, and
its test asserts that this build refuses those bytes. Reader 9 belongs to the durable job
ledger of C26. The lane that wires the import takes the next reader number and raises
`DATASET_READER` and the registry together, and the cutoff does not change it. The
acceptance cases of the phase are a plain store created, written, reopened, branched, cloned and compacted, with the clone
reopened and carrying `format` 2 with its own reader requirement, an activated store doing
the same apart from the clone, since `clone_to` refuses an activated source until item
764 changes that, and a backup and restore of each, all writing `format` 2 and index format 5
and reading only the retained forms, together with the refusal of a `format` 1 dataset,
a format 4 generation and a headerless log.

A fixture labelled with the cutoff commit is written with `scripts/format-fixture.sh` and
committed under `testsuite/formats/`. The two pre-release fixtures `8dd019da` and
`c7a6811c` stay, and `tests/formats.rs` and `cli_formats.rs` check their refusal messages
instead of opening them, as X12 §4.6 says for a fixture outside the window. Each removed
form also gets a hand-written refusal test from a minimal file, so the refusal does not
depend on a 1 MB tarball.

The gates are the format fixtures, `scripts/power-loss.sh` and `tests/power_loss.rs`
unchanged, since the cutoff changes replay of a log with a header in no way, the
instruction-count screen `mise run bench:insn` for WAL replay, and the X14 forge gate for
query paths. The deletion of `Framing::Mixed` from the replay and the probe is
judgment-sensitive durability work. The rest of the phase is routine deletion once the
table above is agreed, and a cheaper worker can take it with the fixture tests as its
check.

### Phase 2. Shared commit publish tail, short-term half (item 484)

This phase extracts three pieces without changing what any path makes durable or in which
order.

`wal::encode_txn` replaces the three copies of the record encoder loop at `store.rs`
7133, `group.rs` 832 and `compaction.rs` 684. It takes the operations, the configuration
record, the next blank node and the seal parameters, and returns the records of one
transaction. The compaction writer passes translated ids through the same function.
`build_relinked` keeps its overlay writer, which writes no commit record.

`SnapshotBuilder` replaces the 12 full `Snapshot` literals. It starts from the previous
snapshot or from an opened generation and sets only what the path changes, so a new field
is added once, with a default, instead of in a dozen places. The 7 struct-update literals
stay, since they already copy from a base.

`Store::publish_committed` is the shared tail that the serial path, the group leader and
the bulk rebuild call after their durable write returns, and it takes two inputs. A
logical commit, which the serial, group and bulk paths publish, performs the WAL index
and quota update, the changelog push, the catalog append, `deltas.noted`,
`note_configuration`, `current.store`, `commits.send_replace` and `embed_noted`. A
generation switch, which the compaction switch publishes, republishes the commit the
store already has after `switch_generation`, so it appends no catalog entry, pushes no
changelog commit and announces no delta, and it calls `guard.rekey` between
`current.store` and `send_replace` as `compact_inner` does today. The compaction tap
stays where it is, since the group path pushes it under the writer lock before it
enqueues and the serial path under the same lock, and a tail that runs after the fence
would change that contract. The serial and group paths disagree on whether the write
guard learns of a commit before or after the snapshot is stored. The shared tail adopts
the group's order and notifies the guard before `current.store`, because a writer that
waits for the publication of commit N and then validates must check against the state
that N left, which the group path guarantees and the serial path does not. The
regression case is a serial writer that waits on `commits` for N and validates at once,
which must see the guard's state of N. The in-memory-only steps `forget_annotations` and
`remember_past` become conditional on the store having no log, so the group path keeps
omitting them for the right reason.

The durability argument is that this phase moves no write. Each path still performs its
synchronization as section 17.4 of [X09](../X09-group-commit-by-default.md) and the
module documentation of `wal.rs` describe. In the serial and group buffered paths the
terms are flushed before the records and both are synchronized together by
`sync_commit_reused`. The compaction catch-up flushes its records before its terms, and
its safety comes from synchronizing the whole candidate before `CURRENT` switches to it,
which the shared tail does not touch. In the direct path the records and the terms go
through the `O_DIRECT | O_DSYNC` handles in parallel from `commit_direct`, and the commit
record's seal, its check of the delta term count and its `unfenced` count let the replay
tell a complete transaction from a torn one, so the order between the two writes does
not matter. Annotations are written before the records in the serial path, whose records
carry no `WAL_FLAG_ANNOTATED`, and in parallel with them in the group path, whose records
carry the flag so that replay treats a flagged tail commit without its annotation as torn.
`wal::encode_txn` takes the flags from its caller and changes neither contract. The
shared tail runs only after the write that makes the commit durable has returned, so no
snapshot is published for a commit that a crash could lose, and `send_replace` follows
`current.store` so a waiter never sees a commit number whose snapshot is not yet current.

The gates are `scripts/nsc-writes.sh` with and without `--no-group-commit`,
`bench-indexed-commit.py`, `power-loss.sh`, `tests/power_loss.rs`, `group_runs.rs` and
`bench:longwrite`, with no commit path slower than the screen's 10% rule. This is
durability-sensitive work and its planner implements it. The encoder extraction is
routine once the signature is fixed.

### Phase 3. Budgeted readers through a zero-cost Control trait (item 830)

One trait replaces the four carriers.

```rust
pub(crate) trait Control {
    const CHECKS: bool;
    fn check(&mut self, bytes: u64) -> Result<()>;
    fn reserve(&mut self, bytes: u64) -> Result<()>;
    fn release(&mut self, bytes: u64);
}
```

`Unlimited` implements it with `CHECKS` false and empty inlined methods, so a reader
generic over `C: Control` compiles to the ordinary reader when called with `Unlimited`,
as `Meter for ()` does in `keyset.rs`. `ReadLimit`, `ColdBudget`, `Preparation` and
`WriteOptions` implement it, and the 92 `|| Ok(())` closures disappear. `Unlimited`
replaces only the call sites that pass no control at all today. A read whose `ReadLimit`
has no memory cap still checks cancellation and the deadline, so it keeps a `ReadLimit`
whose memory member is absent, and the regression tests of each stage include a
cancelled and a timed-out read with no memory cap. A `Stride<N>` helper replaces the
hard-coded 16, 1,024, 4,096, 65,536 and 64 KiB intervals with one place per reader that
says how often it checks, and the stride is a const generic so that `Unlimited` removes
the counter too.

The stacks move in three stages, each a lane of its own with the same gate.

1. History, WAL replay and changelog. `history_limited.rs`, `changelog/readonly.rs`
   and the `_limited` twins of `wal.rs` fold into their ordinary readers. The fifteen
   `memory.is_some()` forks of `snapshot_at_inner` and the `Option` of
   `WalCursor::next_inner` become the trait's constant. The read-only twins of
   `branching/readonly.rs` keep their read-only open, which is a different behaviour,
   but share the reader bodies.
2. Vocabulary scanners. The `_checked`, `_controlled` and `_fallible` forms of
   `vocab.rs`, `vocab/delta.rs`, `vocab/fsst.rs`, `vocab/cold.rs` and `vocab/numeric.rs`
   fold into the const-generic readers that already exist there. This stage waits for
   item 409, which settles the cost of controlled preparation, and runs under
   `mise run bench:insn`.
3. Cold open, commit, index and the remaining readers in `cold.rs`, `cold/linked.rs`,
   `commit.rs`, `index.rs`, `managed.rs`, `preview.rs`, `lifecycle.rs` and `backup.rs`.

The gate of every stage is that `bench:insn` shows no increase in instructions for
vocabulary scans and WAL replay, the X14 forge gate holds for query paths, and the
controlled tests that exist for each twin still pass against the unified reader with the
same budgets. Binary size and the compile time of `sparkles-core` are recorded before and
after each stage, since monomorphization can grow both, and a growth above 5% gets a
follow-up item. The trait and the first stage need judgment, since they decide the
signature every later reader takes. Stages 2 and 3 are routine once the first has landed,
and a cheaper worker can take them one file at a time with the controlled tests as the
check.

### Phase 4. One load plan (item 831)

`LoadPlan::choose` in `store.rs` takes the inputs the four rules read today and returns
`Bulk` or `Transactional`. The inputs are the head's emptiness, the size as a quad
estimate from `estimated_quads`, a batch length or a stream probe against a byte bound,
whether every source is a small reader, whether the write is restricted to some graphs
through `WriteOptions::graphs`, whether the transaction checks triple-level write
protections, which `requested` records, whether it carries the capability to change
managed graphs or control records, whether the patch has met a delete row, and
`bulk_threshold`. The table below is the current
behaviour, which the first commit of the phase encodes as a table test before any rule
changes, and the second commit unifies the rules by the decisions it records.

| Entry point | Bulk when | Threshold test | Cases it lacks |
|---|---|---|---|
| `load_with` | The write is unrestricted, the sources are not small streams, and the head is empty or the estimate is above the threshold. Small streams means an empty head, at least one source, every source a reader, and the readers holding at most `SMALL_STREAM_BYTES`, 8 MiB, of decompressed bytes in total when read ahead. | The estimate is strictly above. | It has no probe of large streams against the threshold. |
| `replace_with` | The write is unrestricted and the estimate is above the threshold or the streams exceed eighty bytes per threshold quad. | The estimate is strictly above. | It has no empty-head case. |
| `insert_bulk` | The batch reaches the threshold, and the transaction checks no triple protections and carries no managed capability and no control records. | The length is at or above. | It has no size estimate and no small-reader case. |
| `patch_apply` | The patch has met no delete row, whether or not the row deleted anything, and its additions reach the threshold, after which `insert_bulk` applies its own rule. | The length is at or above. | It has no estimate and no restriction input of its own. |

The unified rule takes the strict test everywhere, gives `load_with` the large-stream
probe of `replace_with` for a store with data, and treats a triple protection, the
capability to change managed graphs, control records and a delete row as reasons for the
transactional path of a batch. A load into an empty store keeps the empty-head case of
`load_with`, a rebuild unless every source is a stream that ends within
`SMALL_STREAM_BYTES`. The rule as first written also gave `replace_with` that case and its
small-stream exception. The maintainer kept a replacement into an empty store on its
earlier rule instead, a transaction unless its estimate or its streams are above the
threshold, because the rebuild's fixed cost made a first PUT of a few quads many times
slower, as the outcome below records. A graph restriction keeps sources on the transactional path, since a rebuild from sources
does not check each quad's graph. A batch from `insert_bulk` or a patch has its graphs
checked as it is staged, so a restriction does not keep it out of a rebuild, as before the
phase. The table test includes a patch whose delete row removes nothing and still takes
the transactional path. The group admission's
`Fallback::Bulk` reads the same plan. SPARQL `LOAD` stayed transactional in Phase 4, and
item 846 added `Entry::SparqlLoad` for a single-operation `LOAD`, as [decision 4](#decisions)
and the Outcome section record.

The gate is the load benchmark of [docs/benchmarks](../../benchmarks/README.md) at 1.05M
and 10.5M with no load slower, and the table test, which records the plan each entry
point chooses for every row and boundary above, so a later change to the rule is visible
in one place. The phase is routine, with the table as its specification.

### Phase 5. Smaller storage duplicates (item 832)

* The zig-zag delta varint encoder of `index.rs` `encode_column` and `builder/runs.rs`
  `encode_block`, with their matching decoders, share one delta-coding step. The
  compression framing stays separate, since the index writes LZ4 frames with a prepended
  size and the builder's runs go through `builder::codec`. This is codegen-sensitive and
  needs an Intel measurement of the builder and of block decoding before and after.
* `Delta::predicates` drops the last `imbl::OrdMap`, and the `imbl::Vector` uses of the
  spatial index follow if the measurement of `geo/index.rs` allows, after which the
  dependency leaves `Cargo.toml`.
* Test scaffolding leaves production code. The ungated `#[doc(hidden)]` hooks
  `set_clock`, `wal_direct_active`, `vocab_direct_active` and the vector pause hooks
  move behind `cfg(test)` or the `failpoints` feature. The `ordinary_sync_probe` points
  inside `publish_log` are already behind `cfg(test)` and observe three distinct moments,
  the choice of the direct or buffered branch, the capture after synchronization and the
  observation after the writer is released, so they stay at those boundaries and only
  their scaffolding is shared.
* `parse_source` and `parse_source_into` in `io.rs` share one ladder, since the second
  is a prefix of the first.
* History reconstruction waits for items 23 and 52 and stays out of this phase.

Each item is routine and small, and the phase lands as separate commits. Its gate is
`scripts/ci.sh --fast --changed` plus the measurements the first two bullets name.

### Phase 6. A group of one is the ordinary commit (item 833)

The long-term half of the publish tail removes the serial path. Every commit encodes
through `wal::encode_txn`, enqueues, and is written and published by the leader of its
fence, which is itself when the queue is otherwise idle. The leader already writes the
prefix's records and terms through the write-through handles when they fit, as item 446
built, and falls back to buffered writes with `fdatasync` otherwise.

The durability contract of the result is the group's, not the serial path's, and the
phase says so rather than claiming equivalence. The fence synchronizes the same three
files, the log, `delta.vocab` and `annotations.bin`, that the serial path synchronizes,
but it writes the annotation in parallel with the records instead of before them, and its
records carry `WAL_FLAG_ANNOTATED` so that replay treats a flagged tail commit whose
annotation is missing as torn, as `replay_wal` does today for grouped commits. A commit
that today takes the serial path, with its annotation durable first and no flag, would
after this phase recover under the flag rule instead. That rule is already the one
`crash_images_keep_every_acknowledged_commit` and `power-loss.sh` prove for grouped
writers, and the phase adds the direct and buffered cases of a group of one with a
missing annotation to those tests before it removes the serial path. The `unfenced` count
of a group of one is the speculative head less the published head, which is zero only
when no earlier commit is still unpublished, so the phase keeps the count as the group
computes it and does not assume zero. Publication stays in commit order because only the
leader publishes and the next fence publishes after the last one has. The in-memory
store, which has no log, keeps a short path that builds the snapshot and calls
`publish_committed`.

The latency hypothesis is that serial cost falls, because the idle-path admission that
item 448 measured at about 1,000 user instructions goes and the leader keeps
`commit_direct`. It is a hypothesis until the writes benchmark measures it, and a
measured slowdown that the screen accepts gets a follow-up item in the same change.

The gates are those of Phase 2 plus the
[writes benchmark](../../benchmarks/writes/README.md) on an Intel benchmark worker to
verify serial latency. The implementation builds on items 446 and 447, the idle-writer
optimization from item 448 and the shared publish tail from Phase 2.

### Phase 7. Partitioned vocabulary and per-range generations

This phase waits for item 14's per-block located deltas and new terms without a full
build, and for items 160 and 343. Its design has two parts, both of which change on-disk
formats under the rules of X11 §7 and X12 §4.3.

The vocabulary becomes partitioned. Each partition holds a sorted key range with its own
sparse index, FSST table and numeric column, and a partition table in `meta.json` lists
the ranges. A compaction that adds terms rewrites only the partitions whose range the new
terms fall in, and the spaced ids of the C13 sketch keep every untouched index block
valid. A lookup from id to key uses the per-partition id array the sketch names.

The generations become leveled. Partial compaction in `store/partial.rs` already rewrites
only the touched blocks when the delta adds no term, but it copies every untouched block
into a new generation and falls back to a full build as soon as the delta names a new
term. The leveled layout lets a compaction leave untouched ranges where they are.
`meta.json` lists the segments of each permutation with the generation that wrote them,
so a reader opens a permutation as a sequence of segments from several builds, and the
partitioned vocabulary removes the full-build fallback for new terms. This is the layout
X17 uploads.

Both are kind 3 changes, read and rewritten at compaction, so `READABLE_INDEX_FORMATS`
gains format 6 and `builder::FORMAT_VERSION` moves to it, and the first release's format
5 stays readable for one window. The phase begins with a measurement item, since the C13
sketch asks for the lookup cost of spaced ids before any decision, and the design is
settled in its own spec section before implementation. Its gates are the X14 forge gate,
the two-hop-count query at 5,000 changes falling from 8.6 ms toward its compacted 5.1 ms,
the write cost of the located deltas within the 5% that item 14 allows, and the format
fixtures. The whole phase needs judgment.

### Phase 8. Bounded-memory index build

`BuildOptions::sort_mem_quads` already bounds the quads sorted in memory, store callers
set it through `StoreOptions::build`, and runs beyond the budget are merged into the
permutations by `merge_runs`. The peak of a bulk load is nevertheless 2.9 times QLever's
on the LUBM closure, so some allocations escape the bound. The phase begins by measuring
which ones, with the vocabulary batches, the hot-key table, the run merge buffers and the
decoded columns of the catch-up as the candidates, and then bounds the ones that matter
under one build budget that the caller sets. Its acceptance criterion is a measured peak
RSS within a stated factor of that budget at 1.05M and 10.5M, not a recorded RSS alone.
It waits for item 40 and is independent of the other phases. It is judgment work in the
builder, with routine option plumbing.

### Parallelism

Phases 1, 2, 4 and 5 are independent and can run as four lanes at once. Phase 1 deletes
reader code in `wal.rs`, `history_limited.rs`, `index.rs` and `vocab/delta.rs`, Phase 2
changes the writer side of `store.rs`, `group.rs` and `compaction.rs`, Phase 4 changes
the loader entry points of `store.rs`, and Phase 5 touches `index.rs`, `builder/runs.rs`
and `io.rs`. Phases 1 and 2 both edit `store.rs` and `compaction.rs`, so the first to
land merges forward and the second rebases its tests. Phase 3 follows Phase 1, since the
cutoff removes the legacy branches that its readers would otherwise carry. Phase 6
builds on Phase 2 and the idle-writer optimization from item 448. Phase 7 follows item
14 and Phase 1. Phase 8 follows item 40 and nothing in this spec.

### Routine and judgment

Routine work, which a cheaper worker takes with the named tests as its check, is the
deletion of the removed forms in Phase 1 after the table is agreed, the encoder
extraction in Phase 2, stages 2 and 3 of Phase 3, Phase 4 and Phase 5 apart from the
encoder measurement. Judgment work, which its planner implements, is the replay and
probe changes of Phase 1, the shared tail and guard order of Phase 2, the trait and first
stage of Phase 3, Phase 6 and Phase 7.

## Candidate phases

These phases keep their earlier descriptions and get a number when their prerequisites
land.

**Write forwarding and linearizable replica reads.** Add `minCommit=latest`, write
forwarding from a replica with the caller's identity over mutual TLS, and `minCommit` as
a write precondition. F10 Phase 3 names them, while items 66 and 280 do not. It depends
on items 63, 66 and 280.

**Clone fast path for sources with a delta.** Share base index files and carry the
source's delta so a busy dataset clones in seconds, and record reflink timings. Today
`clone.rs` shares files only when the delta is empty and the generation is not linked,
and any commit since compaction forces a full rebuild of 38.5 s and 1.44 GB at 10.5M.

**Remaining format-policy work.** Add the release fixture job, background rebuild of
vector and spatial indexes with unknown file versions, and a WAL header migration plan.
Only full-text honours the rule that derived files never need migration. It depends on
items 24, 34 and 59.

**Replica scope.** Follow every dataset of a primary, keep replica-local text and vector
indexes, bootstrap in-memory replicas and stream bulk commits. It depends on items 52, 66
and 280.

**Read-only open of a held data directory.** Let a second process open a store
read-only without the exclusive lock, for checks, inspection and embedded readers. Every
local command fails on the lock while a server runs.

**Sharding, distributed query and distributed reasoning.** Hash-partition permutations
and the vocabulary, run exchange-based distributed joins through a coordinator, and add
distributed semi-naive evaluation. Sparkles runs as a single node. Reasoning above 10B
triples and data beyond one host need it. It depends on items 66 and 280. This phase is
deferred until the condition under Design constraints holds.

**Prebuild remaining derived structures before the switch.** Prebuild the ShEx typing
cache and full-text checkpoint between build and catch-up. C13 names the hook, and
spatial and vector already use it. It depends on item 14.

**Direct tabular-to-loader streaming.** Feed the CSV converter straight into the loader
instead of spooling and reparsing N-Triples, and speed the CONSTRUCT-template path. C05
deferred this until measured, and the measurement shows a quarter of load time and five
times the table size on disk.

**Multi-region replicas and region-aware routing.** Run cross-region async replicas with
lag objectives, region-aware read routing and WAN write forwarding. F10 has no region
concept. Phase 3 write forwarding is the nearest piece. It depends on item 66.

## Formats added after the cutoff

Item 933 adds the control keyspace of [C26 §7](../C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility)
to the first-release forms. It registers `control-log` version 1 for `control.log`,
`control-checkpoint` version 1 for `control.bin`, `wal` version 3, which is version 2 with
control records, and dataset reader 9 for the keyspace and the job ledger. Only a store
with jobs enabled writes them, and its reader requirement keeps a build without them from
opening it. Every reader refuses a version it does not know through `FileKind::refuse`,
and the backup manifest requires the feature `control/1` for a backup that holds them.

The write-ahead log keeps its record size, its transaction boundaries, its commit
numbering and its durability rules. A control record sits inside an ordinary commit.
Every parser that frames transactions, checks a seal or looks for a later commit as proof
of durability, including `wal_torn_from`, the probes, `WalCursor`, the reverse readers,
`wal_end` and the integrity check, includes control records in the transaction and its
checksum and checks their placement, frame length, padding and commit flag in a log of
version 3. Every reader that decodes quads, including forward and reverse replay, the
branch metadata replay, diffs, the change log and the full-text recovery, decodes only
insert and delete records, since several of them read every record that is not a
configuration record as a quad today. Branch overlays stay quad-only. A transition
without quads is written to `control.log` and is not a commit. The control checkpoint is
written under the writer before a compaction or a bulk commit switches `CURRENT`, so a
generation switch never discards a control frame that no other file holds, and a switch
installs a new log only at the version the store writes at that moment.

Dataset reader 12 adds the [C26 application outbox and recurring jobs](../C26-durable-jobs-and-delivery.md#outcome).
Their version 1 values use the existing control frame. Jobs settings keep format 1,
with profile 2 for application destinations. Captures declare reader 12 when they
contain these settings or records. The `configurationRequirement` field preserves
the native or imported history requirement when another feature raises the dataset reader.

Dataset reader 13 (`ANALYSIS_READER`) adds [F22 maintained analysis](../F22-analysis-lifecycle.md#outcome)
records (`KIND_ANALYSIS`) over the C26 control keyspace (`ec06c4577`). Datasets enabling
`analysis` definitions raise `minimumReader` to 13 durably so older releases refuse them
cleanly.

The writer drains earlier commits and encodes the control frame in the same WAL
transaction as the quads. It seals and leads a fence for that commit alone while
holding the writer lock. The fence makes the commit durable, then publishes the snapshot
and then the control state. This order follows [C26 §7.1](../C26-durable-jobs-and-delivery.md#71-ordering-against-the-write-ahead-log-and-the-commit-tail).

## Decisions

The maintainer took the recommended answer to each question below, and the roadmap
follows them.

1. **Dump and reload for every pre-release form.** The alternative is one `migrate`
   step that compacts a pre-release generation into the first-release format, as X12
   §4.4 allows for the index. The recommendation is dump and reload, because there is no
   release and no database outside the repository to carry forward, and the step would
   keep every legacy reader alive to read its input. The existing `delta-vocab` step goes
   with its reader.
2. **Phase 1 before item 343.** The roadmap orders item 343 before item 479 so that the
   release writes the dataset-local codec settings in their final form. The deletion of
   pre-release readers does not depend on that, and a later settings change follows the
   ordinary format rules. The recommendation is to start Phase 1 now with a fixture
   labelled by its commit, and to keep the dependency only for the release fixture job
   of the format-policy phase, which writes the `0.1.0` fixture after item 343.
3. **One index format.** The first release could keep writing format 3 for a generation
   without features and 4 with them, as X11 §7.2 chose to keep pre-release readers
   working, and keep the sparse index optional. The recommendation is one format, 5,
   which is format 4 with the `features` list always present and `vocab.idx` required,
   since a second write form and an optional file serve nobody after the cutoff and the
   mandatory index then has a version of its own.
4. **SPARQL `LOAD` and the load plan.** `LOAD` stayed transactional in Phase 4 so that an
   update kept one memory and lock profile. Item 846 added `Entry::SparqlLoad` to
   `LoadPlan::choose` for a `LOAD` that is the only operation of its request, following the
   strict threshold rule of `replace_with` so small loads stay transactional and large
   unrestricted loads take the bulk rebuild path. Multi-operation requests, calls inside an
   open write transaction and graph-restricted writes stay transactional. The Outcome
   section records the measured memory and lock profile.
5. **The import transport's reader.** The unwired import transport writes `minimumReader`
   one above the build's `DATASET_READER` for an imported destination, which is 10 now
   that reader 9 belongs to the job ledger. The recommendation is to
   leave it to the lane that wires the import, which raises `DATASET_READER` and the
   registry together once the capability has a contract, and not to widen the registry
   to make staged bytes open before then. Item 61, which wires the import, names the
   mismatch.

## Dependencies

* The unified WAL commit path built on items 446 and 447, the idle-writer optimization
  from item 448 and the shared publish tail from Phase 2.
* Items 4 and 14 settle cold reads and per-block deltas before the layout changes of
  Phase 7.
* Item 409 settles the cost of controlled preparation before the vocabulary scanners move
  to the Control trait in stage 2 of item 830.
* Item 343 lands before the `0.1.0` release fixture of the format-policy phase, and the
  format cutoff of item 479 lands before the release artifacts of items 58 and 59.
* Fragment composition in [X18](../X18-fragment-composition/README.md) follows this
  workstream.

## Acceptance gates

* Writes keep their durability and crash recovery. The guards are `scripts/nsc-writes.sh`
  with and without `--no-group-commit`, `bench-indexed-commit.py`, `power-loss.sh`,
  `tests/power_loss.rs`, `group_runs.rs` and `bench:longwrite`.
* The instruction-count screen of item 473, `mise run bench:insn`, shows no increase for
  vocabulary scans and WAL replay when a reader moves to the Control trait or the cutoff
  removes a branch from replay.
* Query paths meet the forge gate of X14. Load paths meet the load benchmark at 1.05M and
  10.5M, and write paths meet the writes benchmark.
* Every on-disk format change has a version, and a reader refuses a version it does not
  know with a message that names the dump-and-reload path. The cutoff's fixtures prove the
  refusal of each pre-release form, and the fixture labelled with the cutoff commit opens,
  checks clean, answers its recorded queries and takes a write and a compaction.
* The plain and encrypted spill matrices of `test:w3c` run for the phases that touch
  `index.rs` or the cursor readers, which are Phases 3 and 5.
* Binary size and the compile time of `sparkles-core` are recorded for each stage of
  Phase 3, and a growth above 5% gets a follow-up item.
* Every measured slowdown that a gate or screen accepts, including one judged to be
  noise, gets a roadmap follow-up item in the change that accepts it, as the engineering
  rules require. Effects under about 5% and the codegen-sensitive changes of Phases 3 and
  5 are measured on an Intel host.

## Non-goals

* In-place downgrade, which X12 keeps out of scope.
* Consensus replication through Raft or quorum writes, which waits with sharding.

## Design constraints

Sharding, distributed query and distributed reasoning stay deferred. They are
reconsidered only if the billion-scale benchmarks of item 452 show a single-node ceiling.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the
published papers, standards and public documentation of these sources: Zero-cost
abstraction pattern in store/keyset.rs, LSM leveled compaction, QLever LocatedTriples,
HDT, RDF-3X dictionary split, QLever index builder, TriAD, Trinity.RDF, distributed RDFox
(Ajileye, Motik and Horrocks ISWC 2021), Aurora global databases and CockroachDB regions.
No code from another project is copied.

## Outcome

The `partitioned` format supports the `default-gspo-v1` feature at dataset reader
19, which [new datasets without named graphs](#partitioned-as-the-default-index-format)
use by default. The writer checks the default graph while emitting SPO. It omits GSPO
ranges and derives the graph count from the deduplicated row count. Readers
rotate block and segment fences into logical order and resolve column offsets
in physical order. Full verification checks the graph on every projected row
and compares all seven orders. A mixed fold rebuilds all seven orders.

The replication manifest carries the captured dataset reader, index format
and feature list. A follower checks the staged generation before recovery.
Legacy captures that advertise reader 5, format 5 and no features must still
satisfy their physical requirements and cannot use reader 19.


OpenAPI describes the optional `Sparkles-Write-Source` identifier on direct,
dataset URL and stored SPARQL updates. The server rejects malformed identifiers
with `400` before reserving feed capacity. A full feed or overlapping source
returns `503` with `write-backpressure` and `Retry-After: 1`.

For item 847, every permutation holds a segment directory, including an empty
permutation. The whole-column reference decoder builds one entry per block
from the test writer's metadata. A stored permutation still requires its
`.seg` file. Bounded scans and point probes check column and frame boundaries
in the same reader. Every vocabulary holds a sparse directory. Empty
vocabularies allocate no hint slots. If a read budget cannot retain the group
keys, the open validates the mapped index and uses an empty directory in
memory. Lookups then search the mapped block offsets. These changes leave
the generation and sparse index formats unchanged.

Sparse index version 2 adds a 32-byte SHA-256 digest of the framed entries after
the 24-byte header. Generations with a newly written vocabulary declare the
required feature `vocab-idx-digest`. The reader checks both the digest and the offset and first
key of every group against the mapped vocabulary. It checks the same group
boundaries for version 1 and refuses other versions. A controlled open that
cannot retain the sparse index verifies the mapped entries without keeping
decoded keys. Cold-open measurements at both target scales remain part of 848.

The two segmented replay tests for 849 use a compacted format 5 base with its
cache off. A short segment fits the same cap that refuses a full segment. Both
directions check caller allocation totals, durable bytes and the exact retry state.

Phase 1, the first-release format cutoff of item 479, is built. `dataset.json` is
written as `format` 2 with reader 5 or more, the generation index as format 5 with its
feature list and a required `vocab.idx`, and every pre-release form is refused with the
dump-and-reload message: a `format` 1 dataset or a reader below 5, index formats 2 to 4,
the headerless write-ahead log, delta vocabulary version 1 and backup key slot format 1.
A format 5 generation without `vocab.idx`, or with one that does not describe its
vocabulary, is corrupt. No `migrate` step is registered, and the tests exercise the
migration machinery through a synthetic step. The legacy framing of the log,
`Framing::Mixed`, `fold_legacy`, `walStrictFrom` and the folding of legacy commits, is
deleted. The replay, `sparkles check` and the read-only prefix prover refuse a first
record that is neither a header record nor zeros, and read a record of zeros alone as a
header that a crash tore at the log's creation, which the open reads as an empty log and
creates again, with the generation directory synced before the writer starts. The open
and `check` also read a log of zeros longer than one record as that torn creation, while
the prover refuses it, a conservative difference for a read-only reader. The fixture
`testsuite/formats/35e7cae4` was written at the cutoff commit, and the two pre-release
fixtures stay for their refusal tests in the engine and through the command line. Items
847, 848 and 849 record the follow-ups, a required `Segments` and `Sparse` without an
`Option`, a full key check of `vocab.idx` at open, and allocation admission tests of the
historical base lookup on the segmented layout, which replace the two whole-column tests
that went with the refused layout. The gates were the format fixture tests,
`tests/power_loss.rs`, `group_runs`, the `sparkles-core` lib tests, the `bench:insn`
instruction screen and the review rounds recorded in the lane's audit directory. The
screen compared the cutoff with its base on 17 metrics and flagged none, with the WAL
replay and the open of 2000 commits within 0.1 percent of the base and every
vocabulary case within 1 percent.

Phase 2 is built. `wal::encode_txn` in `store/wal.rs` encodes a transaction's records for
the serial, group and compaction writers, which pass their own flags and unfenced count
through a `Seal`, and the compaction writer passes translated ids. `SnapshotBuilder` in
`store/snapshot.rs` replaced the twelve full `Snapshot` literals with two starts, an
opened generation and the previous snapshot, and the seven struct-update literals stay.
`Store::publish_committed` in `store/publish.rs` takes a logical commit from the serial
path, the group leader and the bulk rebuild, and a generation switch from the compaction
switch, which calls `guard.rekey` between `current.store` and `send_replace`. The tail
notifies the guard of a logical commit before `current.store`, which the group path did
and the serial and bulk paths did after, and a regression test holds a serial committer
and a bulk committer right after their publication while a waiter woken through
`commits` reads what the guard knows. The compaction tap stays under the writer lock in
each path, and the quota accounting stays with each path's write, since the serial path
counts the growth of its files and the group leader settles a prefix's reservations. No
write that makes a commit durable moved, and no synchronization changed order. The
bookkeeping around the publication did change places. The compaction clock and the
writer head move before the catalog append on the serial and group paths, and the bulk
path writes the generation's prefixes before the tail appends its catalog entry, so a
failed prefix write leaves the catalog and the snapshot in step. No on-disk format
changed.

The first stage of Phase 3 is built for the WAL and history readers. `budgeted.rs` defines `Control` with two
constants, `CHECKS` and `ACCOUNTS`, and the carrier's type rather than its memory member
chooses how a reader is controlled. `Unlimited` has neither and compiles to the ordinary
reader. A stride carrier, which is `HistoryCeiling` in `store.rs` for a historical read
without a cap, checks cancellation, the deadline and the history cache's capacity every
64 Ki records through `check_delta`. An accounting carrier, which is `ReadLimit` or
`ColdBudget`, checks each record and charges each allocation before it is made, as the
`_limited` twins did, and it does so whether or not its memory member is present. Every
former `_limited` call site passes an accounting carrier, so a controlled read without a
cap, such as a read-only branch read, keeps its per-record checks. The plan's two kinds
of control became three for that reason. The trait's `check` and `remaining` take
`&self`, because a reader hands one carrier to its helpers and closures and these only
read it. `reserve` and `release` are not part of the trait yet. A stage 3 reader that
charges will take `&mut C` and reborrow it for these readers. `read_limit` lends the
carrier as a `ReadLimit` to the index readers that are not generic, `contains_limited`
above all, and `Unlimited` lends one of no control. Stage 3 removes it. `Stride<N>` is a
const-generic mask that is never due for `Unlimited` or an accounting carrier.

`WalCursor` has one `next_with` in place of `next_inner(Option)`, one `open_with` and
one `seek_to_with`, and `apply_forward` and `apply_backward` each have one body in place
of their `_limited` twins. The accounting form keeps the smaller I/O buffers, the
transaction preflight and the chunked checksum, and the other forms keep the megabyte
buffer and the 4 MiB backward chunk. `snapshot_at_inner` chooses a carrier once and
`snapshot_at_with` is generic over it, so its forks are the constant. `materialize`,
`wal_point`, `HistoryState::owner`, `MemHistory::get` and `Store::inherited` each have one
body. An accounting `wal_point` still builds no sparse index, and the bounded cache
insertion stays apart from the ordinary eviction, since both are behaviour rather than
accounting. The `history_generation`, `len` and `retained_bytes` twins stay, since the
readers they call belong to stage 3. `resolve` and `resolve_limited` share one body,
`resolve_in`, whose locks are controlled only under an accounting carrier. The bounded
entry keeps its refusal of an invalid snapshot name and its controlled wait for the
writer's head, and its `NotFound` for a time before history now names where history
starts, as the ordinary one always did. `history_gone` and `mem_gone` are the
`Unlimited` forms of `history_gone_with` and `mem_gone_with`, and both forms of
`reconstructable` merge through one `merge_ranges`, which builds and heap-sorts its
ranges in one vector and charges each step only under an accounting carrier. A stride
read therefore resolves, waits and reports a missing commit exactly as before. The
read-only branch reads of `branching/readonly.rs` replay their logs through the generic
`apply_forward` and `apply_backward` with an accounting carrier. Their other
`_controlled` helpers read commit files, cold vocabularies and annotations, which belong
to stage 3. No query path, executor, index reader or spill path changed in this stage,
so the X14 gate and the spill matrices of `test:w3c` have nothing of it to measure, and
the batch screen covers the query paths as usual.
#### Item 1062 read-only change-log reader

Item 1062 consolidated the recovery path. `changelog/readonly.rs` reads captured
descriptors into borrowed record views,
while `changelog.rs` reads its in-memory segment index into owned records, so the two
share only their codec and are not twins of one reader.

The `bench:insn` screen gained five historical reads, forward and backward with and
without a cap and a forward read from a sealed generation, whose first read scans the log
with the uncontrolled cursor. The screen's case string moved to version 3, so older
baselines no longer compare. Against its base on one laptop, with the median of three
processes of user-space instructions, WAL replay of 2,000 commits and both opens took
1.000 of the base's count, the four historical reads 0.998 to 0.999 and the sealed read
1.000. The ordered, unordered and checked FSST vocabulary reads counted the same
instructions as the base. The front-coded reads moved by up to 0.7% of the base in
either direction, inside the spread of their own processes at one commit. In ten
processes of each binary, the front-coded random lookups counted 58.30M instructions in
four processes of the base and in seven of the stage, and lower counts in the others that
depend on where the data lands, so the two binaries draw from the same counts and no
case's range lies above the base's. An intermediate commit of the stage had moved the
vocabulary cases by up to 3.9% through the single codegen unit's inlining, and the
finished stage does not. The `insn_screen` binary's text grew by 0.08%. The compile
time of `sparkles-core` before and after the stage is still to be timed on a quiet
host.

The third stage of Phase 3 is built for the cold, commit, index, link, history,
branching and lifecycle readers. `budgeted.rs` adds `BudgetControl` for mutable
accounting carriers (`Unlimited` and `ColdBudget`), implements `Control` for
`Preparation`, `WriteOptions` and `FnControl`, and adds `read_lock` and `no_wait` to
`Control`. Under `Unlimited`, every accounting step compiles away and file, JSON and
digest helpers lower directly to `std::fs`, `serde_json` and `sha2`. Twenty-four twin
readers fold into generic implementations: `Segments::open_with`, `PermIndex::open_with`,
`PermIndex::contains_with`, `decode_point_column_with`, `for_each_key_range_masked_with`
and `for_each_segment_rows` in `index.rs`; `Snapshot::scan_between_cols_with`,
`distinct_first_with`, `for_each_graph_id_with`, `Store::history_generation_with` and
`Store::resolve_under` in `store.rs` and `store/history_limited.rs`;
`Generation::open_base_with`, `open_sealed_with` and `retained_bytes_with` in
`store/cold.rs`; `read_link_with`, `apply_overlay_with` and `Generation::open_linked_with`
in `store/link.rs`; `parse_dataset_with`, `read_dataset_file_with`,
`decode_gen_commit_bytes_with`, `read_gen_commit_with` and `walk_catalog_with` in
`commit.rs`; `decode_file_with`, `checked_document` and `checked_file` in `history.rs`;
`any_by_id_with`, `normalize_with`, `listed_with` and `Control::lock` in
`store/branching.rs`; and `WeakLink::upgrade_with` in `store/lifecycle.rs`. Ordinary
`read_catalog` now shares `walk_catalog_with` and refuses a recognized primary header with
a future version before `Catalog::open` reconciles it, while keeping a zero version
reconcilable on the ordinary path. The `limit.read_limit()` bridges in `store/wal.rs` and
the unified index, link, branching and lifecycle readers are removed. `read_limit` still
serves Stage 2's vocabulary bridges (`dvocab.len_limited` and
`dvocab.resident_bytes_limited`), `Control`'s default lock and refusal helpers,
`HistoryCeiling` lock acquisition, `cache_limited_snapshot`,
`authenticate_retained_generation`, and `ColdBudget` initialization in
`history_generation_with` and `retained_bytes_with`.

The second stage of Phase 3 finishes item 830 across the vocabulary stack. `budgeted.rs`
extends `BudgetControl` with `key_step`, `read_from`, `read_mutable_prefix` and `crc32`,
removes its three vocabulary-specific bridge methods, implements `Control` for
`task::Control` and adds `FnMutControl` for fallible closure callers. `vocab/cold.rs`
folds `hash_with`, `compare_with`, `equal_with`, `copy_with`, `Index::find_with` and
`Index::insert_with` onto `BudgetControl`, keeping chunked `FxHasher` fingerprints
identical between `Unlimited` and controlled opens. `vocab/numeric.rs` folds `open` and
`open_controlled` into `NumColumn::open_with`, and `vocab/fsst.rs` folds
`first_byte_with` over `Control` and `measure_with` over a zero-cost `SuffixMeasure`
trait. `vocab/delta.rs` folds `parse_delta_with`, `open_read_only_with`,
`open_layered_with`, `extend_read_only_with`, `len_with`, `resident_bytes_with` and
`with_control`, removing the `dvocab.len_limited` and `dvocab.resident_bytes_limited`
`read_limit` bridges across `store.rs`, `store/cold.rs`, `store/branching/readonly.rs`
and `store/configuration_history/validation.rs`. `vocab.rs` folds `Sparse::read_with`,
`Sparse::decode_with`, `Vocab::open_with`, `boundary_with` and `AppendVocab::push_with`
onto `BudgetControl` and `Control`, and introduces zero-cost `BlockScratch` and
`HintAdmit` traits so `decode_block_with`, `get_sorted_with`, `find_with`,
`prefetch_sorted_with`, `prefetch_value_pages_with` and `prefetch_terms_with` serve the
unlimited, checked, owned-checked, exact and controlled-capacity paths from single
implementations while preserving the unchecked dense loop and plain checked register loop.

Item 1062 unifies the change-log and read-only change-log codecs in `store/changelog.rs`
and `store/changelog/readonly.rs`. A single `decode_record_with` generic over `Control`
and a zero-cost `RecordSink` trait serves `OwnedRecordSink` for owned `Record` values,
`ViewRecordSink` for borrowed `RecordView` slices with in-place trailing entry
validation, and `TimestampRecordSink` for timestamp-only validation. Shared `Control`
and `BudgetControl` helpers (`read_settings_with`, `crc32_with`, `frame_with`,
`read_exact_at_loop_with`, `read_exact_at_with`, `arc_bytes_with`, `valid_utf8_with`,
`arc_text_with`, `decode_meta_with`, `footprint_with`, `read_file_frame_with`,
`ChangeLog::read_with`, `SegIndex::decode_with`, `ChangeLog::index_with`,
`ChangeLog::read_index_with` and the hole sorting and deduplication helpers shared by
`HoleCollector::finish_with` and `ReadOnlyLog::scan`) replace the `_checked` twins and
the duplicate decoders and hole normalizers in `changelog/readonly.rs`. The quiet-Intel
`bench:insn`, `sparkles-core` binary size, compile time and spill matrix acceptance
measurements for Stage 2 and Stage 3 run at the batch gate before push and are appended
here once recorded.

The bulk builder deduplicates each chunk after its first sort. Its temporary runs
share a versioned header and an exact row count. An interrupted batch or failed
write cannot finalize a shorter replacement. Staged and reference loads reject
blank node ids in the query-local range. The change log checks captured source keys
against the parsed count before deduplication. With incomplete evidence it compares
the two states within budget or retains a summary.

Phase 4 is built. `LoadPlan::choose` in `store/load_plan.rs` takes a `LoadInputs` and a
`Sizes` that reads a source's estimate or probes its streams only when the plan depends
on it, and `load_with`, `replace_with`, `insert_bulk` and `patch_apply` ask it. The
first commit encoded the four earlier rules in the table test, and the second applied
the unified rule above with the strict test. The maintainer kept one exception to the
text of the rule. A batch from `insert_bulk` or a patch under a graph restriction checks
each quad's graph as it is staged and may still take a rebuild, while loads and
replacements under a restriction stay transactional. `replace_bulk` now returns the
quads its sources parsed, duplicates included, through `Builder::input_quads`, as the
transactional replace and `Store::replace` documented, and `rebuild_locked` returns that
count. Every reader source of a load or a replacement gets its decoder and its
`Controlled` stream before the plan is chosen, so a stream that never yields a quad stops
at the write's deadline whichever plan runs. Before, a load into a store with data, a
restricted write and a probe skipped at a saturated bound parsed such a stream without
that check. A dry run of a transactional load or replacement into an in-memory store is
no longer refused by the memory limit while its sources are parsed. The first refusal is
kept with its sizes and its stage, the parse of a load or the preparation of a
replacement before its transaction opens, and the preview then gives the outcome and the
error the write itself gets in the order it meets its checks, with or without a net
change. On `atlas`, with
base `8baa5686` and the phase's load path at `2c08d2b0` interleaved, `sparkles load` of
1.05M quads into an empty store took a median 0.558 s on the base and 0.557 s on the
phase over seven rounds, and 10.5M quads took 4.448 s and 4.418 s over five, with peak
RSS within 2%. Another lane's benchmark ran on the host during these rounds, so they
show parity rather than a publishable time. The ignored `load_plan_timing` test at 1M
quads, built at `2c08d2b0`, measured a stream load into a store with data at 1.57 s to
1.63 s on the bulk path against 2.01 s to 2.23 s transactional, persistent and in memory.
With the empty-head case given to `replace_with`, a first PUT of 10 to 1,000 quads into
an empty dataset took 21 ms to 34 ms against 0.7 ms to 8.5 ms on the base. A second rule
that sent every load or replacement of up to 8 MiB into an empty store to a transaction
removed that cost, but about 150 tests across the workspace failed under it. They, and
features such as characteristic sets, `sparkles vector create` and the spatial status,
expect a small first load to build a base generation, while under that rule its quads
stayed in the delta until a compaction. The phase therefore kept the earlier rule of a
replacement into an empty store, and item 1097 follows the rebuild cost of a small first
POST, which both builds pay. On `atlas`, with base `8baa5686` and the phase at `0027d406`
interleaved over 15 rounds, the median first PUT of 10, 1,000 and 50,000 quads took 1.02,
0.99 and 0.84 times the base's time on a persistent dataset and 1.00, 1.13 and 0.98 times
in memory. The in-memory ratio at 1,000 quads swung between 0.56 and 1.79 with the order
of the arms, so it reads as noise and requires no open roadmap follow-up. The median first POST
took 1.01, 1.00 and 0.94 times the base's time persistent and 1.02, 0.99 and 0.97 times in
memory. The gates were the table test, the entry-point tests, the deadline tests at the
default and the saturated threshold, lane CI and eight review rounds. Durability, the write-ahead
log and the on-disk formats did not change.

Item 1097 routes a first unrestricted file load or buffered POST through a transaction
up to the smaller of 8,192 estimated quads and the configured bulk threshold. A zero
threshold selects the builder. This provisional cap comes from paired first-load
probes and still needs release validation. The stream probe, held-byte rule, mixed
stream and file rebuild, graph restrictions, replacement and SPARQL rules are unchanged.
The first file transaction stages source prefixes before publication and keeps the
empty-document receipt. It runs no fallible index build after commit.

An empty base contributes zero to exact predicate counts. Statistics for predicates
confined to the delta include their distinct subjects and objects. Characteristic-set
queries scan until a base is available. Vector and spatial searches include the delta
overlay. Local index creation compacts a nonempty dataset with an empty base before
building files or reporting base diagnostics. Tests that require packed identifiers,
generation files or a bulk receipt request a base explicitly.

Item 846 extends `LoadPlan::choose` with `Entry::SparqlLoad` for a SPARQL `LOAD` that is
the only operation of its request. It follows the strict threshold rule of `replace_with`
on both empty and non-empty stores, so a small file or HTTP stream stays transactional and
avoids the rebuild's fixed cost, while an unrestricted file whose estimate exceeds
`bulk_threshold` or an HTTP stream whose decoded bytes exceed `bulk_threshold * 80`
(20 MiB at the default threshold of 250,000 quads) takes the bulk rebuild path through
`Store::load_sparql`. A graph-restricted write, a multi-operation update request and an
update inside an open write transaction stay transactional so that per-quad graph checks,
triple protections and multi-operation atomicity are unchanged. `LOAD <uri>` and
`LOAD <uri> INTO GRAPH <g>` keep their default-graph remapping and named-graph retention
across all RDF, Jena and OWL functional-style syntaxes, and a bulk `LOAD INTO GRAPH`
leaves the commit's default-graph change flag false. Repeating an above-threshold `LOAD` of
already-present ground quads preserves the head commit, returns `committed: false`,
skips commit-only branch protection and publication-fit checks, and still registers newly
declared source prefixes. For a single-operation `LOAD` through `run_single_load`,
`LOAD SILENT` carries source-error provenance through preparation, probing and parsing so
it hides only source, fetch, format and parse failures (returning an unchanged-head
receipt) while preserving permission refusals, outbound timeouts and response-size
ceilings, outbound and decompression budgets, cancellation, deadlines, preconditions, write
guards, publish hooks, dry runs, managed-graph boundaries, storage limits and store or
builder failures. Multi-operation updates and `update_in` stay on the legacy transactional
handler, where outbound policy timeouts and raw response-size limits still surface as
`Error::Invalid`.

File permission checks, codec detection, outbound HTTP requests and the stream size probe
now run before the exclusive writer lock is acquired, so network latency and stream
probing no longer block concurrent writers. Once the plan is chosen, the bulk path holds
the exclusive writer lock across the generation build, write-guard validation and atomic
`CURRENT` switch while concurrent readers continue lock-free against the previous
snapshot. For an HTTP `LOAD`, stream probing holds at most `bulk_threshold * 80 + 1`
decoded bytes in memory (with buffer capacity capped at that limit) before the parse starts
and releases that prefix buffer once replayed; a file `LOAD` buffers nothing to choose its
plan. An approximate directional profile on an 8-vCPU, 16 GiB Boat worker in release builds
at 1,000,000 N-Triples quads (~80 MiB) loaded into a 1,000-quad seeded store (one process
per arm; Boat timings are approximate rather than a quiet Intel host A/B, recorded in the
[loading report](../../benchmarks/loading/RESULTS.md#bulk-sparql-load)) measured wall time,
peak resident set (`VmHWM`), maximum concurrent snapshot read latency and the first
observed `WriterBusy` probe sample (`first_busy`, polled every 1 ms to estimate pre-lock
time at millisecond resolution rather than the writer's full hold interval). A persistent
file load took 1.811 s and 575 MiB peak RSS on the bulk path against 3.009 s and 1,011 MiB
transactional, and a persistent loopback HTTP load took 1.376 s with a 12.8 ms first busy
sample and 560 MiB peak RSS against 2.287 s and 1,014 MiB transactional. An in-memory file
load took 1.192 s and 798 MiB against 2.090 s and 1,013 MiB, and an in-memory HTTP load
took 1.750 s with a 13.8 ms first busy sample and 778 MiB against 2.190 s and 1,016 MiB.
Maximum concurrent snapshot read latency stayed within 5 to 27 µs during all bulk rebuilds,
and each bulk load left an empty delta. Durability, the write-ahead log and the on-disk
formats did not change.

Phase 5 is built apart from the `imbl` maps. `index::encode_deltas` writes the zig-zag
delta varints of an index column frame and of a run block's column, and
`index::decode_varints_strided`, the index's decoder with its eight-byte fast path, reads
both. It writes every `S`th element of its output, so the run reader decodes a column
straight into every fourth word of the flattened keys and the index's frames use a stride
of one. Tests pin the varint bytes of a sample column in a column frame and in a run block,
which the shared coder writes unchanged, and check that the strided decode matches
the contiguous one in each of the four columns for row counts on both sides of the
eight-value step. They also check that the strided decode rejects a missing value, a value
left over and a truncated last value. The new
`delta_coder_bench` harness times the four cases over 2^20 sorted keys on one P core. The
first shared version decoded a run column into a 256 KiB scratch vector and copied it into
the keys. On `atlas`, in five interleaved A,B,B,A rounds, it left the run encode and the
index's encode and decode within the spread of their rounds, and made the run decode
slower in every round, 14.35 against 11.98 ns a key in the medians, which is about 20%. An
instruction count on the laptop had found that version's run decode 4.4% shorter. A profile on the laptop put the extra cycles in that copy, whose stores
stride 32 bytes through a megabyte of keys. Decoding in place removed the copy. On a
laptop P core over two interleaved rounds the run decode then took 41.3 million cycles a
pass against 45.1 million before the sharing, and the index's decode 38.8 million against
41.4 million, with the encodes unchanged. On `atlas`, in five interleaved A,C,C,A rounds against the
version before the sharing, the run decode took 11.55 against 11.99 ns a key, 4% faster in
every round, and the index's decode 11.06 against 11.90 ns, faster in every round, while
the medians of both encodes stayed within 1%. `bench:insn` reaches neither coder, so the harness stands in for it. It ran with the
default features, whose run blocks use LZ4, while the server's builder uses zstd.
The ungated test hooks `set_clock`, `wal_direct_active`, `vocab_direct_active`, the
vector pause and sequential-build hooks, the full-text failure, checkpoint and tick hooks,
`Spill::inject_fault` and `io::parse_lines_in_blocks` build only for tests or with the
`failpoints` feature, and `sparkles-core` and `sparkles` turn the feature on for their own
tests through a dev-dependency on themselves, so a run of one package keeps every test a
workspace run has. The `ordinary_sync_probe` points of `publish_log` call empty inline
functions outside tests in place of their `cfg` blocks. `parse_source` and
`parse_source_into` choose their first rung, Jena's syntaxes, the functional-style syntax
or a buffered document, through one `Rung`, and a buffered document of either is parsed by
one whole-slice parser, with a test that both entry points agree for every parse mode,
codec and kind of data. Item 1152 replaced the `imbl` maps and vectors that Phase 5 left,
as the [outcome of item 1152](#item-1152-outcome) describes. No on-disk format changed.

The query matrix on `atlas` compared Phase 5, d05e6b9d, with its base, 5f3f69c2, at 1.05M and
10.5M triples with one and twelve Rayon threads, in eager and streamed execution. No query of 0.3 ms or
more read 5% slower with twelve threads. At 1.05M with one thread, a 24-round confirmation run found
the execution of `lang-filter` 1.08 times as long in both modes, and streamed `optional-chain` 1.063
times as long in client wall time with its execution time unchanged. At 10.5M with one thread, an
eight-round first pass without a confirmation run found `lang-filter` 1.08 to 1.09 times as long in both
modes and both metrics, and `optional-chain` within 2.1%. On `stanley`, the batch 46 commit 416186c8,
which includes item 1204's ASCII key check, and the same commit with d05e6b9d merged count the same
user-space instructions per request within the noise floor of the counts, with ratios from 0.9996 to
1.0012 over the 31 benchmark queries in both modes and eight rounds. These cells therefore point to code
placement rather than added work, and [item 1246](../../ROADMAP-DETAILS.md#performance-follow-ups) confirms them on the forge matrix
after the push.

Item 1208 closes a tenth-byte overflow gap in the shared delta-varint decoders of Phase 5
and the temporary pattern run reader. `read_varint10` loops over the first nine bytes and
validates the tenth byte only after nine continuation bytes, accepting `0x00` or `0x01` and
rejecting `0x02` through `0xff` as corrupt so that index column frames and builder run blocks
cannot truncate values wider than 64 bits. `read_varint_checked` and `patterns::read_run`
apply the same tenth-byte bound at shift 63 for bounded point column reads, temporary pattern
runs and the other checked varint callers, and `patterns::read_run` checks cumulative subject
addition for overflow. Unit tests cover every overflowing tenth byte from `0x02` through
`0x7f`, non-terminating tenth bytes, padded tenth-byte zero encodings and round-trips of the
largest valid 64-bit varint across index column frames, bounded reads, builder run blocks and
temporary pattern runs.

### Item 1152 outcome

The `imbl` crate has left the workspace, the three binding workspaces and every workspace
lockfile.
A `BTreeMap` behind an `Arc` would copy the whole map at the first change after a snapshot,
which measured 38 µs a commit at 10,000 predicates, 8.4 ms at a million and 30 ms a frame
for a control state of a million entries, as
[PERFORMANCE-EXPERIMENTS](../../PERFORMANCE-EXPERIMENTS.md#writes) records. The predicate
statistics of `Delta` and the entries of `ControlState` are therefore a `store::pmap::PMap`,
the persistent B+ tree of `KeySet` with a value beside each key and without the range
counts. It shares the node-copy helpers of `KeySet`, whose own code did not change. A clone
shares every node, and a write of one entry copies the nodes on its path from the root to a
leaf, so a commit or a control frame that changes several entries copies a path for each.
A removal also copies the neighbouring child at each level where the child on its path holds
the fewest entries a node may hold, since it prepares that neighbour for a merge before the
leaf changes. That copy happens even when the child keeps enough entries and no merge
follows.

Maps whose keys or values own heap memory, such as the byte strings of the control keyspace,
use nodes of 16 entries in place of 32, so a path copy clones fewer keys. Their binary
searches stop at an equal key, because the branchless search of the standard library made
each step wait for the previous comparison through a key's pointer. With that search and
32-entry nodes, control lookups measured 1.3 to 2.7 times as slow as `imbl` and writes up to
1.7 times as slow. `get_mut`, `remove` and an update through `get_or_insert_with` find an
entry's path in one descent that compares keys, and copy that path in a second descent that
compares none, so a missing key copies no node. A const assertion checks that a node of the
predicate statistics stays within the 8 KiB that `Delta::predicate_bytes_bound` charges for
each node.

The rows that commits add to the spatial index after its overlay was built are kept in a
`store::append_vec::AppendVec`. It is a radix tree of full 32-row chunks with the last,
partly filled chunk beside it, so an append to a clone copies at most that last chunk and the
branches above a new chunk. Iteration walks the chunks in order. A shared tail is copied
into a buffer with room for a chunk, and a tail that fills moves into the tree and leaves no
buffer behind, so a view whose rows end at a full chunk allocates its next buffer at its
next append.

The memory charges keep their logical definitions. `maxControlBytes` counts each control
key and value once, and the spatial `overlay_bytes` counts each tail row once, as before.
Neither counts the structure around those entries. Each branch of a `PMap` keeps a copy of
the largest key under each child to route a descent, so a control map of byte-string keys
holds one more copy of a key for each node below its root, and a write that copies a branch
allocates new copies of its keys. A spatial tail that holds a row reserves room for 32,
which is 1,280 bytes for 40-byte `TailRow` values on a 64-bit build against the 40 bytes the
view charges for one row, and full chunks add their branches and allocation headers. The
spatial formula left out the tree around the tail with `imbl` as well.

A write copies every shared node it changes before it changes any, so a key or value whose
`Clone` panics during those copies leaves a `PMap` as it was, which a unit test checks at
every value clone of a set of writes to a shared tree. The bounds that branches keep are cloned
after a leaf changes, so a panicking key clone there can leave the writer's map
inconsistent. The maps of the store hold integer and byte-string keys, whose clones fail
only when an allocation fails, and that aborts the process. Unit tests compare `PMap` with `BTreeMap` under random
inserts, removals, updates and ranges with integer and heap keys, and check after each phase
that every snapshot kept its entries, that a write to a clone of a million entries leaves
at most one path with a split or a neighbour at each level unshared, and that a missing
key copies nothing. The tests of `AppendVec` cover sizes past three levels of branches and two clones of one version that
append different rows.

A [collection harness](../../benchmarks/writes/RESULTS.md#persistent-collections-of-the-commit-path)
timed both crates in one process on one pinned core of the Boat worker
`bx_4xarzecx`, an AMD Ryzen 9 9950X, against `imbl` 7.0.2, in eight rounds that alternate
the order of the two. Each commit case clones a map and changes one entry, as a single-quad
commit and a control frame do. The table gives the ratio of the medians, `PMap` or
`AppendVec` over `imbl`, at 100, 10,000 and 1,000,000 entries, and at 4,096, 100,000 and
1,000,000 rows for the tails. Boat timings are approximate. The table is the run of an
unhashed working tree of the change before its formatting, which the
[run record](../../benchmarks/writes/runs/2026-11-27-persistent-collections-boat/README.md)
identifies with the others. Two later runs of the sources of d2c524f6, which predate the
repair of removal and tail appends in 6e6405bf, read the random inserts into one map of a
million predicates at 1.89 and 1.98 and the control removal at a million entries at 1.17 and
1.44, after a long test run on the worker. A run of the repaired code of 6e6405bf read the
commits at 10,000 predicates at 1.09 and 1.18, the inserts into one map of 10,000 and of a
million predicates at 1.12 and 1.24, the control removal at a million entries at 1.09 and the
control lookup at 10,000 entries at 1.04, with the spatial tails again at about half of
`imbl`'s time. Item 1246 holds the cases that ran slower, the commits at 10,000 predicates,
the inserts into one map of 10,000 and of a million predicates, the control removal at a
million entries and the control lookup at 10,000 entries, for an Intel host to confirm. The harness times collection operations alone and no
whole-store commit or spatial query.

| Case | Small | Medium | Large |
|---|---|---|---|
| Predicate commit, existing predicate | 0.77 | 1.14 | 1.08 |
| Predicate commit, new predicate | 0.90 | 1.16 | 1.02 |
| Predicate lookup | 0.46 | 0.53 | 0.82 |
| Predicate iteration | 0.62 | 0.47 | 0.56 |
| Predicate inserts into one unshared map | 1.02 | 1.13 | 1.60 |
| Control frame, existing key | 0.93 | 0.95 | 0.96 |
| Control frame, new key | 0.98 | 0.95 | 0.95 |
| Control frame, removal | 1.00 | 1.03 | 1.24 |
| Control lookup | 0.84 | 1.02 | 1.12 |
| Control prefix of 16 entries | 0.79 | 0.85 | 1.14 |
| Spatial tail commit of one row | 0.53 | 0.52 | 0.53 |
| Spatial tail commit of 16 rows | 0.47 | 0.47 | 0.47 |
| Spatial tail iteration | 0.47 | 0.48 | 0.44 |
| Spatial tail lookup by position | 0.50 | 0.52 | 0.49 |

A commit that changes one predicate of a million took 1.44 µs against 1.34 µs, and a control
frame that sets one of a million keys 2.41 µs against 2.51 µs. A commit that appends one row
to a spatial tail took 0.19 to 0.21 µs against 0.37 to 0.39 µs. Building a map of a million
predicates by random inserts took 322 ns an insert against 202 ns. Integer maps with 16-entry
nodes were measured as well and were not kept, as
[PERFORMANCE-EXPERIMENTS](../../PERFORMANCE-EXPERIMENTS.md#writes) records.

### Item 1246 outcome

Each node of a `PMap` is now one allocation that holds its arrays in place, where it was an
allocation for the node and one or two more for its vectors. A copy allocates once, and a
descent follows one pointer for each level. The map no longer uses the node-copy helpers of
`KeySet`. These changes came with it.

* `insert` and `get_or_insert_with` find an entry's place and copy the shared nodes on its
  path in one descent. An insert that splits a node, or that takes the map's largest key,
  walks the same path again without comparing keys.
* A descent for a write checks that a node is unshared by reading its reference count, in
  place of the two atomic writes that `Arc::make_mut` makes for each level. This rests on no
  weak reference to a node ever being made.
* Integer keys are searched by counting the lesser keys of a node, and a branch is searched
  without the bound of its last child.
* `from_sorted_iter` builds a map from strictly ascending entries, filling each node, and
  panics at a key that does not ascend. The decoder of `control.bin` uses it. Shared
  overlays use `try_from_sorted_iter`, which also polls for cancellation at each level and
  after every 64 nodes of a level.
* The leaf capacity is a parameter of the type. Maps of plain entries keep 32-entry leaves
  and the control keyspace keeps 16. Every branch holds at most 16 children, since the copy
  of a branch counts a reference to each child.

The memory bounds follow the new layout. `node_bound` is the exact size of a node's
allocation, where it was twice the room of a node to cover the growth of its vectors.
`mutation_cow_bound` therefore charges two nodes for each level and one for a new root, where
it charged two nodes beyond the path. A unit test compares it with the nodes that inserts and
removals allocate. A branch takes as much room as a leaf, which leaves about half of a
branch of the predicate statistics unused.

On a busy laptop, in [two runs of each build](../../benchmarks/writes/runs/2026-12-24-persistent-collections-wally/README.md),
the cases that item 1246 named came to these ratios over `imbl` 7.0.2.

| Case | Before | After |
|---|---|---|
| Update of one predicate among 10,000 | 1.09, 1.04 | 0.79, 0.84 |
| New predicate among 10,000 | 1.13, 1.11 | 0.77, 0.74 |
| Inserts into one unshared map, 10,000 | 1.24, 1.38 | 0.78, 0.81 |
| Inserts into one unshared map, 1,000,000 | 1.34, 1.31 | 0.77, 0.88 |
| Control lookup among 10,000 keys | 1.06, 1.02 | 1.08, 0.95 |

Control lookups stay near parity. A profile gives 45% of their time to `memcmp` and nearly
all of the rest to the search that calls it, in both crates, with 7 to 8 mispredicted
branches a lookup. Dropping the last bound cut the instructions of a lookup from 903 to 826.
Quiet Intel timing stays open under item 1246, and
[PERFORMANCE-EXPERIMENTS](../../PERFORMANCE-EXPERIMENTS.md#writes) records the node sizes
that were not kept.

### Phase 6 outcome

Persistent WAL transactions use one commit path. Each transaction enqueues its WAL
records, vocabulary changes and optional annotation. A fence leader makes the batch
durable and publishes its commits in order. Disabling batching or falling back from it
seals a fence of one under the writer lock. A writer that finds a healthy idle
coordinator skips speculative admission and predecessor checks under that lock.

The fence uses write-through I/O for the writes that qualify and buffered writes with
`fdatasync` otherwise. A WAL commit with an annotation carries `WAL_FLAG_ANNOTATED`.
Recovery drops a torn tail whose required annotation is missing and retains all earlier
acknowledged commits and their annotations. The crash-image suite exercises this case
with a single writer on both the buffered and direct I/O paths. The WAL and annotation
formats are unchanged.

Each queued commit reserves its records and unwritten terms through synchronization.
For item 1490, an unannotated fence skips the additional reservation for file growth
when the WAL records and a conservative bound on the vocabulary chunks fit in
existing padding. The bound allows one chunk per unwritten key at the longest key
width, including terms left by abandoned writers. Without a growth reservation
the writer disables additional padding even if direct I/O falls back to buffered
writes. The synchronization and publication order stays the same.

The native writes benchmark on `forge` compared `a599af6a` with the pre-merge `3ba8f6d6`.
All eleven serial cases met the 10% p50 and p90 limit. With batching enabled, paired
p50 rose by 2.4% to 3.8% for commits without messages and fell by 24.3% for annotated
literal inserts. The newer build includes intervening engine changes. Item 1490 tracks
isolating and recovering the measured costs. Every receipt matched the reopened history,
and the [writes results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path)
record the full measurements.

[Item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) tracks the remaining work. The plan above replaced
the earlier candidate list for the first eight phases on 2026-11-09 after an audit of the
code, which found about 114 twin readers rather than 80, three publish paths with a
compaction writer rather than three paths alone, a 17-field snapshot rather than 20, and
readable windows wider than the earlier text named.

### Pre-Wave D storage, compaction and resource admission

Point reads remain sparse through repeated cache eviction with checked block-key
boundaries (`173634c9b`). Sparse vocabulary writers check key widths and cumulative
offsets while numeric column writers fall back to lexical vocabulary keys on `u32` rank
overflow (`82464e1c8`, `5b9289679`). On the reader side, vocabulary openers validate
boundary offsets and block counts consistently while normal opens defer interior offset
checks until lookup (`250ed42d1`), poll sparse key comparisons (`6585e6eae`) and refuse
corrupt base probes before delta allocation (`b81344c14`). Bulk loading routes parsing,
vocabulary, sorting and statistics through shared bulk-load grants (`270fc1bab`),
loads independent documents concurrently under one byte grant (`e7f3a7f8d`,
`db2a869e7`), and shares exact per-graph replacement staging (`f53caa11c`, `250ed42d1`).
Online compaction meters output and drains oversized publication tails outside the
writer lock (`06c673250`, `250ed42d1`), startup WAL recovery and reverse history replay
stream validated records under bounded scratch (`6da4536a6`), change capture applies
identical limits to cached and replayed deltas (`192707058`), and per-volume unwritten
bytes are reserved across spill, storage and backup writers (`86f59057e`, `c2fdd8059`,
`8971be02d`).

### Partitioned vocabularies, BP128 columns, virtual GSPO and LSM runs (Readers 15, 18–20)

- **Partitioned vocabularies (Reader 15, `1f2f6da42`).** The `partitioned` format splits
  the vocabulary into sorted key-range partitions with per-range generation segments and
  partial compaction without full rebuilds when new terms arrive. Direct `partitioned` full builds
  also share cgroup-aware CPU budgets, parallel stdin parsing, 16-byte narrow sort keys
  for default-graph builds and shared validated block directories (`1360aa82d`,
  `f2849a5e7`, `96f87c633`, `b1c167dee`).
- **BP128 column compression (`bp128-columns`, Reader 18, `2bd4fca86`, `67ff15f52`).**
  Column frames of `partitioned` ranges negotiate versioned `BP01` packing per range across generation
  publication, compaction and linking. Writers validate reused frames in bounded buffers,
  share header and frame checks with offline verification, and raise `minimumReader` to 18
  whenever packed ranges survive a rewrite or link.
- **Virtual GSPO (`default-gspo-v1`, Reader 19, `d70dabb37`).** Default-graph-only
  `partitioned` builds of new datasets omit physical GSPO
  ranges and project GSPO directly from SPO frames, raising `minimumReader` to 19. Mixed
  graph folds rebuild all seven orders physically, and replication manifests carry the
  captured dataset reader, index format and feature list.
- **Immutable `lsm` runs and single-copy delta (`delta-runs-v1`, Reader 20,
  `f6037bff1`, `785384da9`, `04114d8a8`, `94120da6b`).** On Unix, `SPARKLES_FORMAT7_LSM=1`
  opts into `lsm` generations backed by immutable delta runs and a single-copy mutable
  `Delta` storing one canonical quad per edit with contiguous 32-bit row numbers. Partial
  compaction links the local seed and writes net edits into a new run, merging the two
  oldest runs before adding a fifth and cancelling opposite edits. Generation publication,
  backups, archive import and replication negotiate Reader 20 and `delta-runs-v1`, while
  mixed-graph folds, cold or tier-bound seeds and budget overflows fall back to full
  rebuilds.

### `partitioned` as the default index format

`flat`, `partitioned` and `lsm` name the formats that `meta.json` records as
`format_version` 5, 6 and 7. The numbers on disk and in the wire protocols are unchanged,
and the settings accept them as aliases.

The first index build of a new persistent dataset writes `partitioned`, with LZ4 columns
and with virtual GSPO when it holds only the default graph, on every platform. `BuildOptions::index_format` and
`SPARKLES_INDEX_FORMAT` select another format. The choice applies only while the base is
flat and empty, and a later build keeps the format of the generation it replaces, also
when that generation is `partitioned` and has lost all its quads. A directory without
partitions records a codec other than `front` in the optional `empty_vocab_codec` member of
`meta.json`, so the next build inherits it. The member is additive under
[X12 section 4.3](../X12-release-engineering.md#43-how-a-format-changes): older readers
ignore it and take `front`. The `fsst-vocab` feature stays absent, because readers require
it to match an FSST-coded partition. The empty first
generation and in-memory generations stay `flat`, so the first partitioned build raises
the dataset's reader floor before `CURRENT` moves, as an explicit conversion does.

Virtual GSPO joined the default because physical GSPO repeats the SPO frames of a dataset
without named graphs. A synthetic index of 10,527,319 quads took 298.5 MiB as `flat`, and
254.2 MiB as `partitioned` with virtual GSPO, which is 14.85% less, on `atlas`. Both
were written at `04f10c776`. The saving against `partitioned` with physical GSPO is not
measured. The frames, their row boundaries
and the block directory of the projected order are those of SPO, so a scan decodes the same
bytes. New default-graph datasets therefore need Reader 19 instead of 15 or 17. The choice
belongs to the first partitioned build. A partitioned base with physical GSPO keeps it, also
after its named graphs are dropped, so that upgrading Sparkles neither raises the floor of
an existing dataset nor turns its next partial compaction into a full one. A flat base does
not show whether its dataset is new, because a branch can stay linked to the empty first
generation while the main line builds physical GSPO. A build that replaces a flat base
therefore writes physical GSPO when the dataset or its branch records a floor from Reader 15
to 18. This includes the conversion of a flat dataset with `stats.bin`, which stays at
Reader 17.

`SPARKLES_FORMAT6_DEFAULT_GSPO=0` writes physical GSPO in the first partitioned build and
preserves virtual GSPO on a base that has it already. The value `1` also converts existing
bases. A compaction limited to less than 128 MiB writes `flat` from a base with virtual GSPO
as it does from any other partitioned base. A full build of the `lsm`
writer chooses virtual GSPO when the dataset holds only the default graph, whatever the
setting. A partial flush links the ranges of its base and so inherits physical GSPO where
the base has it. Run files store each change once, and GSPO adds only a 4-byte row number
per change.

BP128 columns stay opt-in. With virtual GSPO, the same index took 375.5 MiB with them,
since SPO and SOP doubled in size.

A partial compaction of a `partitioned` generation runs within the build-memory budget
that a server's pool or `BuildOptions::memory_budget` sets. State that lives to the end,
which is the open members, the new terms and the translated delta, is charged once. The
phases then run one after another and each holds a lease for its working set: the member
writers, a run flush, the statistics update, the pattern tables and the reifier sort. The
statistics cache, the hub tallies, the FSST batch and the reifier sort buffer shrink with
the budget, so that a small delta fits the smallest server grant of 128 MiB. The phases of
known size are tested before any member is written. Buffers that hold keys, the partition
fences and the new vocabulary are charged for their capacity before they are allocated, so
that long keys cannot exceed the budget. A refused charge removes the members
written so far and selects the full build, whose sorts spill within the same budget. An
explicit `CompactOptions::max_memory_bytes` still selects a full build, and below 128 MiB
that build streams a `flat` generation.

A staged bulk load merges into `flat` generations only. It checks the format of the head
again when it captures the head and when it rebases, both under the writer lock, so a
compaction that converts the dataset during the stage sends the load to the locked
builder.

`lsm` was considered as the Unix default and not chosen. An audit of the source found no
durability defect, but its writer switch and delta representation are process-wide, small
private in-memory compactions are refused, and its generations with runs do not tier.
Item 1780 lists the blockers. `partitioned` has neither staged loads nor streaming full
compactions, which item 1781 tracks. No quiet Intel timing backs the default, and item
1772 requires one on `forge` before a release.
