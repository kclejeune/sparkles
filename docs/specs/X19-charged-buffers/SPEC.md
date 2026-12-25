# Charged buffers

## Problem

A cursor operator charges the query's memory budget for the state it keeps between and
within pulls. Several operators have charged a size computed by a formula, such as the
bytes a hash table of a given capacity should allocate, and grown their state at several
places, each with its own charge. Three kinds of defect follow from this. A formula
can fall short of the allocation it stands for. A growth site can allocate before it
charges, or not charge at all. A charge can be released while its storage is still
allocated. None of them changes an answer, so the tests that compare answers do not see
them, and each has been found separately in a different operator.

## Design

### Charged buffers

`Charged<V, A>` in `crates/sparkles-core/src/sparql/charged.rs` owns one collection `V`
and the account `A` that holds its charge. The collection is a `Vec`, a hashbrown
`HashTable`, a hashbrown `HashSet` or `Rows`, a set of rows that pairs a table of row
numbers with a flat arena of the rows' IDs. Its size is read from the collection itself,
as a vector's capacity times its element size or a table's `allocation_size`. The
account is the type the operator already used, a `RetainedCharge` or an `OwnedCharge`,
so moving an operator onto `Charged` buffers does not move it between the query's lock-free
account and its ledger. An eager context without a cursor owner has no retained charge,
and a buffer on it is uncharged.

A buffer grows only in `Charged::grow`. It admits the old allocation and the new one
together before it allocates, since both are live while the entries move, and then sets
the charge to the size the collection reports. A vector doubles where the budget allows
and grows to its exact need where it does not. A hash table's new size is not known
before it allocates, so the caller passes an upper bound, `table_bound`, which is
admitted and then replaced by the real size. A refused admission leaves the buffer and
its charge as they were.

A buffer starts empty, from `Charged::empty` or `Charged::rows`, and is never built over
a collection that already holds entries. A hash table's growth is predicted from its
length and room, and a table with removed entries grows sooner than that prediction.

The charge is lowered only after storage is freed, by `clear_free` or drop. The
collection is declared before the account, so on drop it is freed first. Callers reach
the collection through `Deref` and through named mutators, never through a `&mut` to it,
so no caller has a second growth site. The mutators that add entries to reserved room
check that room in release builds too and panic before they change anything, since an
insert past the room would allocate what no admission covered. Debug builds also assert
that the charge equals the allocation at each growth.

Each buffer has its own charge. Buffers that grow together for each batch are one
buffer. `Rows` holds DISTINCT's hash table and row arena on one charge, and its growth
admits the pair before either allocates. The table grows first, while the old arena is
live, and the arena second, while the new table is live. With the old table `t`, the
table's bound `T`, its size afterwards `T'` and the arena's growth `A`, the pair admits
`max(T, T' - t + A)` bytes beyond what it holds. It tries the arena at the table's room
and then at its exact need, and a refusal leaves both buffers as they were. Two buffers
on separate charges would let the table grow and the arena be refused, which spends room
that the caller then needs for something else.

### Cost

A charge moves only when a buffer's allocation changes, which a doubling vector does a
logarithmic number of times in its length. Operators reserve the room for a whole batch
before they insert its rows, so the per-row path is a plain insert with a room check. The growth path is marked cold. No buffer allocates a fixed-size cache.

### The audit

`crates/sparkles-core/tests/common/heap.rs` is one harness for every audited operator.
It counts the blocks that a counted thread allocates inside a window, by address, so
a free lowers the count only for a block the window counted, whichever thread frees it.
The counted threads are a one-thread Rayon pool, which takes the query's parallel work,
and the engine's block decoders. While a cursor's pulls run, the allocator compares the
counted heap with the bytes the query has admitted, read exactly through the hidden
`QueryCursor::memory_meter`, at every counted allocation. After every pull it compares
both sides again. A pool grant's `used` grows in steps of 64 KiB and is given back only
1 MiB late, so the audit never reads it.

The meter holds its lock across the system call of every allocation, free and
reallocation of a counted thread, and of every free and reallocation of another thread
while a counted block may be live. A counted thread reads under the lock whether a window
is open. A counted block's life is
then one ordered sequence of system calls and counts, so the live bytes are exactly what
the system holds of the counted blocks, whatever a second counted thread does at the
same moment. A meter that counts after the system call, or uncounts before it, reads
low when another counted thread frees during an allocation or a reallocation, or
allocates during a free. The meter's own test stops a counted thread at each of the
three sites and has a second counted thread make the opposite call there, and it fails
when the system calls move outside the lock. The window opens and closes under the same
lock, and its peak is read as it closes, so no call is half counted at either edge. A
test stops the window as it opens, holding the lock, while a counted thread allocates,
frees or grows a block from before the window, and requires the call to wait for the
lock and to count its new block alone. Another stops an allocation between its system
call and its count while the window closes, and requires the close to wait and read the
block. A
block the window counted stays counted when any thread reallocates it, as a free lowers
the count whichever thread frees it. The meter's pointer to the audited query's counter
is set and cleared under the lock too, so no allocation reads a counter that is gone. A
test stops a counted thread after it reads the pointer and before it follows it, drops
the watch on another thread normally and while a panic unwinds, and requires the drop to
wait for the lock. A window that a panic leaves is closed, a window whose block table
filled gives no reading even once its blocks are freed, and the next window starts
clean, which their own tests check.
The lock serializes the counted threads'
allocations while a window is open, which slows the audited fixtures and nothing else.

A reallocated block counts its old and new sizes together, whether the allocator moves
it or grows it in place. This is the rule `Charged::grow` admits by, since whether a
block can grow in place depends on what the allocator holds beside it, which earlier
tests and queries set. Under a rule that counted a block grown in place at its larger
size, a `Charged` growth that stayed in place would read as an overcharge at its peak,
and the two-column DISTINCT fixture's heap peak read 1.28 MB or 1.73 MB from one run to
the next. `AUDIT_REALLOC=exact` selects the larger-size rule. An excess that shows only
under the default rule comes from an operator that grows a block without admitting its
old size beside the new one, and it belongs to item 1192. An excess that shows under
both rules is an undercharge for the operator's own item.

The streamed merge's allocator audit, which item 570's work adds as `cursor_alloc_audit.rs`, has
its own copy of the meter, which counts a block grown in place at its larger size and
counts outside the lock. It moves onto `tests/common/heap.rs` once both are on the
main branch, and its fixtures then read old and new sizes for blocks that grow in place.

The audit reports three excesses. The heap above the ledger inside or after a pull is
an undercharge. The ledger above the heap after a pull is an overcharge. The ledger's
peak above five quarters of the heap's peak is an overcharge inside a pull, which
refuses budgets that the operator's real state fits.

The harness also has a budget-parity sweep, `heap::parity`. For every budget of a range
at which the run without a change fits, the run with the change must fit within a
stated slack and give the same answer. A sweep that crosses no threshold fails, since
it checks nothing.

`crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs` runs one fixture for each cursor
operator, under the query's own account and a pool grant, with batches of 256 and 4,096
rows, and a spilled fixture for the sort, DISTINCT, the hashed grouping and the hash
join. Each fixture names the plan operator it exercises, and the run fails when the
plan has no native node of that operator, so a fixture whose query the planner turns
into another operator or a materialized fallback is seen. The path search is the one
fixture that runs as a fallback. A spilled fixture also fails unless that node's own
`spilledBytes` counter is above zero, so a spill below it does not count. An operator whose charges follow its allocations is held to the exact allowance of
16 KiB on each side, which covers its plan and cursor, and 64 KiB at its peak. A fixture
with a known finding is held to its measured excess rounded up, under the item that owns
it, so a change that makes it worse fails.

## Findings

These readings come from the first run of the audit over the operators as they were.
The spilled fixtures run each spilling operator under a budget its state outgrows, so
that the sort writes and merges runs and DISTINCT passes rows on to later passes.

| Fixture | Reading | Item |
|---|---|---|
| leaf scan | The ledger stands about 1 MiB above a heap of 12 KiB. | 1184 |
| filter | At batches of 4,096 rows the ledger peaks at 713 KiB for a heap peak of 112 KiB. | 1192 |
| filter expression | The ledger peaks at 2.7 MB for a heap peak of 0.4 MB, from the decode of the expression's values. | 1187 |
| group count, ordered group | The count read from the index passes the ledger by up to 108 KiB and 750 KiB inside a pull. | 1185 |
| group by | The hashed grouping passes the ledger by up to 87 KiB inside a pull and keeps 435 KiB charged above its heap after it. Under `AUDIT_REALLOC=exact` its ledger also peaks 238 KiB above five quarters of its heap's peak. | 1185 |
| spilled grouping | The heap passes the ledger by up to 17 KiB inside a pull, and the ledger stays 134 KiB above the heap after it. | 1185 |
| spilled hash join | The heap passes the ledger by up to 18 KiB inside a pull. | 1192 |
| group concat | The ledger stands about 1 MiB above the heap after its pull. | 1185 |
| top k | The ledger stands about 62 KiB above the heap after its pull. | 1186 |
| sort | The ledger peaks at 11.1 MB for a heap peak of 2.9 MB, from the decode of the sort's keys. | 1187 |
| transitive path | The heap passes the ledger by up to 45 KiB inside a pull. | 1188 |
| path search | The heap passes the ledger by up to 340 KiB inside a pull. | 1189 |
| spilled sort | The heap passes the ledger by up to 88 KiB inside a pull, and the merge keeps up to 269 KiB charged above the heap. | 1193 |
| spilled DISTINCT | The heap passes the ledger by up to 56 KiB inside a pull in the spill passes. | 1194 |
| history | The heap passes the ledger by up to 410 KiB inside a pull. | 1190 |
| text | The heap passes the ledger by up to 450 KiB inside a pull. | 1191 |

The scans, BIND, the merge and hash joins, UNION, MINUS, EXISTS, DISTINCT, GRAPH,
sequence paths and slices are within the exact allowance. The hash join fixture joins on
an object whose input is ordered on its subject, since the planner joins the audit
store's other patterns by merge, and the spilled hash join runs over the store of
`spill_join.rs`.

The audit also ran on the tips of five branches that change cursor operators, under both
realloc rules, with the allowances above. Three of them read beyond an allowance, and
each excess shows under both rules, so it belongs to the operator's own item.

| Branch tip | Reading | Item |
|---|---|---|
| bf0a4c6e, native leaf cursors | The history reader keeps about 223 KiB charged above its heap after a pull, and its ledger peaks 143 KiB above five quarters of its heap's peak. | 1190 |
| 71695554, paths | The path search keeps about 71 KiB charged above its heap after a pull at batches of 256 rows. | 1189 |
| e23b0b6e, merge traps | The spilled DISTINCT holds about 68 KiB above its ledger inside a pull at batches of 4,096 rows, past its allowance of 64 KiB. | 1194 |

The tips ace44fca and 023b0d6c of the native leaf cursors and 368a6fc1 of the merge
fan-out are within every allowance.

### DISTINCT

DISTINCT keeps the rows of unordered and segmented input in a set of `Charged` buffers
on the query's retained account. A single column is a hash set of its IDs. Wider rows
are a hash table of row numbers and an arena of their IDs, which grows toward the
table's room so that the two stay in step, both in one `Rows` buffer. When the table
grows, the arena's share of that room is at most the rows the set needs or twice the
table's old room, whichever is more, which is the size the set grew to before the move.
Hashbrown rounds a table's room up to a power of two of buckets, so a first growth or a
large batch leaves the table room for many more rows than the set needs. An arena sized
to all of that room takes room that the operators above a spilling set need. In the
duplicates fixture below its first growth took 12,288 bytes more than before the move,
and the sort above the numbered DISTINCT was refused at a budget of 196,608 bytes that
the operator fitted before. A query that may
spill stops growing the set before a growth that would take the predicted size of its
buffers to the pass's threshold, before a growth whose new allocations taken whole
exceed the room left, or when a growth is refused. The prediction is the bound each
buffer would grow to, so a one-column set is predicted as its table alone and no longer
with the bytes of rows it does not keep, and it freezes later than it did.

The rule on new allocations keeps the room that the set left before the move, when it
admitted its old and new buffers at once. A wider set's growth needs less than its new
allocations, since its table is replaced before its arena grows. Without the rule the
set grew into that room, and the sort above the numbered DISTINCT fixture was refused at
294,912 bytes, a budget it had fitted.

A set that grows where a formula of its final size froze it holds more when it freezes
later, so less room is left for the scratch of a frozen batch. A frozen batch therefore
passes its rows on in ranges whose scratch fits. A range whose scratch is refused before
any of its rows are written is halved, so the rows of each partition keep their order,
and a refusal of the scratch of one row is the query's.

`crates/sparkles-core/tests/integration/charged_parity.rs` sweeps seven DISTINCT fixtures, single
and wider rows, segmented, two numbered below an ORDER BY and two spilled ones, over a range
of budgets in steps of 4 KiB or 32 KiB. Each fixture pins the budgets of its sweep that
it fitted before the move, read at commit 74f229b9, and the budgets it fits now and did
not then, together with its answer before the move as a row count and a digest of the
rows, which follows their order in the numbered fixtures. The second numbered fixture
pairs the objects of each subject, which recur every 3,000 subjects, so rows tied on the
order key arrive as A, B, A across batches and spills. Its own test derives from the same
query without DISTINCT that the rows repeat and that the order of their first rows
differs from that of their last, and requires the DISTINCT's answer to be the first.
It fits the budgets it fitted before, 196,608 bytes and every budget from 262,144. Every pinned budget must fit
with that answer and no slack, and a budget that fits or misses outside the pins fails,
so a hole inside a range is seen as well as a higher smallest fit. The plan must run one
native DISTINCT, numbered in the numbered fixtures, and the spilled fixtures must spill
from that node. The wider-row fixture fits from 1,769,472 bytes where it needed
1,933,312, the one-column spilled fixture from 40,960 where it needed 57,344, and the
wider spilled fixture from 98,304 where it needed 131,072. A change of fit between two
steps of a sweep is not seen.

## Acceptance criteria

1. Every cursor operator has a fixture in the audit, and a fixture without a named item
   holds the exact allowance.
2. For each operator moved onto `Charged` buffers, removing one of its charges fails its
   fixture.
3. A moved operator fits every budget that it fitted before the move within a slack that
   its tests state, as `heap::parity` checks.
4. Instruction counts per request of a query that runs a moved operator show no
   increase beyond the host's noise floor when no budget binds, and a timing run on an
   Intel host confirms it.

## Outcome

The `Charged` type, the shared audit and a fixture for each cursor operator are in
place, with spilled fixtures for the sort, DISTINCT, the hashed grouping and the hash
join, and every fixture checks the plan operator it exercises. The first run's findings are
recorded above with their items. DISTINCT is on `Charged` buffers. Removing the charge
of its arena or of its one-column set, or admitting a growth only after it allocates,
fails its fixtures. Its seven parity sweeps, one of them with rows that repeat across
batches and spills, fit every budget they fitted before the move, with the answers they
gave. Every fixture in `cursor_memory_audit.rs` has since moved under
`Allowance::EXACT`. The spooled merge allocation audit uses it as well.

Item 1193 brought the external sort and deep offset fixtures within the exact
allowance. The sort charges the column and ID buffers used by vocabulary
prefetch and releases them before decoding. On a sparse mapped vocabulary,
both serial and parallel decoders admit the list of block indexes before
prefetch and reuse its credit for key reconstruction. The serial decoder admits the
temporary bound for each vocabulary key, then retains the allocated text
and live vectors. A run reserves sort positions after the decoder releases
its scratch. Merge heads transfer decode credit to their own frames without
populating the scalar value cache.

On `wally` the [heap audit](../../benchmarks/memory/RESULTS.md#external-sort-memory)
measured at most 8,915 bytes above the ledger inside a pull and 8,251 bytes
above it afterward. The ledger never exceeded the heap after a pull. The
test also stops at the first spill read to check run writing independently.
The ordered 4,096-row sweep retained every fit from `55cfccef0` without
slack. Merge frames then added reuse of adjacent `Arc`-backed text keys and
stepped decode credit in `856f7c008` and `fc11363bb`.

On quiet `atlas`, six A,B,B,A rounds on one pinned thread compared `55cfccef0`
against `b6365e2e8`. Across `55cfccef0..b6365e2e8` under a 2 MiB spill cap,
`order-by-expr-spill` stayed within the instruction noise floor at 0.9982
instructions and 1.016 CPU time, `order-by-few-keys` dropped 9.5% in
instructions to 0.9054 and 12.4% in CPU time to 0.876, and
`order-by-many-keys` dropped 26.3% in instructions to 0.7372 and 28.5% in CPU
time to 0.715. Those runs qualify the spilled `ORDER BY` workload, including
few distinct dictionary keys, on quiet `atlas`. On the paired unbounded screen
over the full range, `expr-order-key`, `group-avg`, `range-topk`,
`two-hop-count`, auto `distinct-join` and auto `distinct-obj` stayed within the
instruction noise floor, and `knows-reach` dropped 30.1% in instructions with
0.782 auto and 0.786 streaming CPU time. Seven query-mode pairs across four
queries flagged higher across the full range (`order-by-full` at 1.0222 auto
and 1.0221 streaming instructions, `star-join` at 1.0127 and 1.0133,
`optional-chain` at 1.0095 and 1.0094, and streaming `distinct-join` at
1.0023), while streaming `distinct-obj` had ratio 0.9934 with a 95% interval of
0.9801–1.0028 spanning 1.0.

A three-pair isolating bisect on quiet `atlas` (four A,B,B,A rounds, 5 warm-up
and 20 counted requests per query and process over `distinct-join`,
`optional-chain`, `order-by-full` and `star-join` in `auto` and `streaming`
modes) separated item 1193 from the rest of the Step 4 range. Pair 1
(`55cfccef0` vs `b802e9941`, Batch 20B) flagged 7 of 8 query-mode pairs
(`order-by-full` 1.0223 auto and 1.0224 streaming, `star-join` 1.0126 and
1.0133, `optional-chain` 1.0093 and 1.0094, and streaming `distinct-join`
1.0029), isolating all unbounded increases to Batch 20B (with
`Vocab::decode_block_with` in `d9aa59fdc` as the leading candidate), which
remains tracked in
[item 1754](../../ROADMAP-DETAILS.md#query-costs-in-item-1754). Pair 2
(`b802e9941` vs `3d6b3da29`, Batch 20A / item 1193) returned 0 of 8 flagged
(`verdict: clean`, zero flags within the instruction noise floor), with
`order-by-full` at 0.9997 auto (95% interval 0.9995–0.9999) and 0.9996
streaming (0.9996–0.9997) and `distinct-join` at 1.0000 auto (0.9999–1.0002)
and 0.9991 streaming (0.9991–1.0000). Pair 3 (`3d6b3da29` vs `b6365e2e8`,
post-Batch 20A including merge-frame `Arc` key reuse and stepped decode credit)
also returned 0 of 8 flagged (`verdict: clean`, zero flags within the
instruction noise floor), with `order-by-full` at 1.0000 in both modes and
`distinct-join` at 1.0000 auto and 1.0001 streaming.

An isolated interleaved elapsed-time A/B on quiet `atlas` directly comparing
`b802e9941` against `3d6b3da29` (four A,B,B,A rounds, 20 timed requests per
query and server process, user busy loops, 2.8% same-binary spread, 0.00% CPU
steal, identical sorted TSV answers) confirmed criterion 4 in wall and server
execution time: `distinct-join` moved from 1.279 to 1.276 ms `execMs` (0.998,
-0.2%, per-round B/A 1.000, 0.998, 0.995, 0.998) and 2.904 to 2.901 ms wall
(0.999, per-round B/A 0.995, 0.998, 1.001, 1.001), `order-by-full` moved from
15.928 to 15.710 ms `execMs` (0.986, -1.4%, per-round B/A 0.954, 1.012, 0.983,
0.996) and 49.240 to 49.225 ms wall (1.000, per-round B/A 0.981, 0.998, 1.004,
1.001), and geometric means were 0.992 (-0.8%) `execMs` and 0.999 (-0.1%) wall. The matched two-revision
four-arm query gate on quiet `forge` (`55cfccef0` vs `b6365e2e8`) likewise
showed zero `>= 0.3 ms` execution regressions on matched `base-streaming` vs
`tip-streaming` (`order-by-full` 16.198 to 16.180 ms at 1 thread and 7.239 to
6.968 ms at 12 threads; `distinct-join` 1.273 to 1.276 ms at 1 thread and
1.350 to 1.349 ms at 12 threads). Item 1193 and acceptance criterion 4 for the
external sort are therefore complete. Raw tables and provenance live in
[step4-baseline-b6365e2e8](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/README.md),
[atlas-1193-unbounded-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-1193-unbounded-summary.md),
[atlas-1193-spilled-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-1193-spilled-summary.md),
[atlas-bisect-1-batch20b-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-1-batch20b-summary.md),
[atlas-bisect-2-batch20a-1193-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-2-batch20a-1193-summary.md),
[atlas-bisect-3-post-20a-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-3-post-20a-summary.md),
[atlas-1193-elapsed-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-1193-elapsed-summary.md),
[atlas-1193-elapsed-samples.tsv](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-1193-elapsed-samples.tsv)
and
[forge-ab-55cfccef0-b6365e2e8-summary.md](../../benchmarks/synthetic/records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-summary.md).
In-memory sort and filter key decoding have since settled to `Allowance::EXACT`
in `cursor_memory_audit.rs` (see below), while narrowed item 1187 tracks criterion
4 instruction counts and Intel timing for both response policies.

Roadmap item 1183 shipped with the move of DISTINCT. A timing run on `forge` compared
74f229b9, the build before the move, with 62f72e53 at 1.05M quads, with one Rayon thread
and no budget that binds, in eight rounds of A, B, B, A per execution mode with pinned
fresh servers. Both passes were valid and both builds returned the same answers.
Streamed `distinct-two` took 1.008 times as long and streamed `distinct-two-wide` 1.033
times, 51 µs and 1.07 ms more, with every round above 1. The same two queries under
automatic execution, `distinct-join` in both modes and the queries under 0.3 ms showed
no real difference, and streamed `distinct-one` and both class queries took 0.965 to
0.975 times as long. Acceptance criterion 4 is therefore not met for the two streamed
queries, and [roadmap item 1237](../../ROADMAP-DETAILS.md#performance-follow-ups) holds both costs with their recovery.
Instruction counts per request were not taken for this run. The
[memory results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/memory/RESULTS.md#charged-distinct-buffers) give the
table and the [run record](../../benchmarks/memory/records/charged-distinct-2026-11-20/README.md)
the samples. The charged and DISTINCT unit tests ran on x86-64 only, together with the
8-byte group rule run through its parameter, and a native ARM64 run waits for the ARM64
jobs of the GitHub workflow.

### Recovery of the DISTINCT costs

`26c671fd2` changes how the row set of DISTINCT and grouping works inside the same
admissions. A growth of its table allocates the new table and reinserts the rows in the
arena's order, where hashbrown's own growth reads the arena in the table's order. Both
tables are live during the move, as the growth rule admits. The move checks for cancellation
before each 1,024 rows and once after the last, and an interruption returns its own error
and leaves the old table. Keys of several columns fold each ID before hashing, so `partitioned` grid labels no longer give every row one table tag. Rows
of two columns use an insert with a fixed key and one probe. An ordered run of at most 16
rows that starts and ends in one batch is compared row by row and is not added to the set.
The set still makes room for the run. A set that skipped it could first grow at a later run
and then need a larger admission, since a growth holds the old and the new allocation
together, and `a_short_run_keeps_the_admissions_of_later_runs` pins this with 512 bytes for
the set.

On `forge`, `distinct-two-wide` at `26c671fd2`, before the room for short runs and the checks
of the move, executes 0.962 times the instructions of `2f5906169` and takes 0.916 times the
CPU time. The grouping queries `predicate-subjects`, in both modes, and `types-grouped`, in
automatic mode, were flagged or split and need a rerun. `distinct-two` now plans as a semi-join ordered on both
output columns and keeps no set, so the cost measured in November no longer applies to its
plan. The first elapsed-time run was invalid for its spread.
[Item 1237](../../ROADMAP-DETAILS.md#performance-follow-ups) stays open until the final build
shows that both costs are recovered. The
[run record](../../benchmarks/memory/records/distinct-hotpath-2026-12-25/README.md) holds the
counts and the samples.

### Grouping, sort-key decode and remaining cursor operators

Wave D5 (`ccf486be6`: `abe90e8db`, `e389a111c`, `31c6cf15c`, `5c8ba0a43`, `4b06923f9`,
`f0accc029`, `ee08e9123`, `47003aca5`) closed item 1320 and brought every fixture in
`crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs` under `Allowance::EXACT`,
with criterion 4 timing recorded separately from heap parity.

- **Grouping and aggregates (item 1185 core).** `crates/sparkles-core/src/sparql/group/op.rs`,
  `crates/sparkles-core/src/sparql/group/acc.rs` and `crates/sparkles-core/src/sparql/cursor/group.rs`
  charge grouping keys, growing aggregates, spill jobs and frame storage before
  allocation across both eager and cursor execution. Item 1185 remains open for
  criterion 4 unbounded instruction counts and Intel timing confirmation.
- **Decoded sort and filter keys (item 1187 core).** `crates/sparkles-core/src/sparql/exprcache.rs`
  and `crates/sparkles-core/src/sparql/sortkey.rs` admit the decode bound and settle
  decoded `ORDER BY` and `FILTER` keys to their built sizes. Item 1187 remains open
  for criterion 4 instruction counts and Intel timing of `ORDER BY` and `FILTER`
  queries in both modes. The arithmetic `FILTER` audit includes the overlap of
  per-block columns with the final table, as well as the key runs and mask.
  The columns retain their capacity charges until the copy finishes.
- **Audited cursor operators and BIND reuse (item 1320; items 1144, 1192 cores).**
  Spill file credit stays held through the last reader while frame decompression
  and pending directories are admitted before growth (`crates/sparkles-core/src/spill.rs`,
  `crates/sparkles-core/src/sparql/cursor/joinspill.rs`,
  `crates/sparkles-core/src/sparql/cursor/merge.rs`,
  `crates/sparkles-core/src/sparql/cursor/extsort.rs`). `crates/sparkles-core/src/sparql/cursor/bind.rs`
  admits distinct BIND misses as they grow and caps retained reservation steps
  (closing item 1320). Every cursor heap-parity fixture in
  `crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs` passes
  `Allowance::EXACT` with per-operator excess allowances removed. The spooled
  merge writer uses `create_charged` for the run and file key and reserves
  frame storage and slice headers until the writer finishes. The allocation
  audit uses `Allowance::EXACT` for this run. Item 1187 and the cursor
  timing gate cover the outstanding instruction counts and Intel timing.

## Provenance

The design comes from Sparkles' own operators and their audits. It uses no outside
source beyond the hashbrown crate, a workspace dependency pinned at 0.16.1. Its
documented `allocation_size` gives a table's size, and the bound a table is admitted at
follows that release's bucket rule. The rule raises a small table to fill its control
group. With the 16-byte groups of SSE2 on x86 a table of one-byte entries gets room for
at least 14 entries and one of two- or three-byte entries room for 7, and with the 8-byte
groups of ARM64 and the portable implementation a table of one-byte entries gets room for
7. `Charged` chooses the group width as that release chooses its group implementation. A
hashbrown upgrade rechecks `the_bound_covers_every_table_size`,
`a_table_of_bytes_grows_within_its_bound` and
`the_predicted_room_matches_hashbrown_for_small_entries`.
