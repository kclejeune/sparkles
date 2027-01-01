# X07: Cold sparse reads

> **Status:** implemented in part, Phases 1 to 4.
>
> **Phases:** I/O accounting, batched constant resolution, prefetch, scan-specific read
> windows, segmented index-format-3 blocks and the optional prewarm of `serve --prewarm`
> are available. The four cold targets are met and the 1.01B dense gate A5 holds. The
> counter-cost gate A2 and the follow-ups that the [Outcome](#not-done) lists remain open.
>
> **User docs:** [I/O profile](../API.md#the-io-profile),
> [cold reads](../internals/OPTIMIZATIONS.md#cold-reads) and
> [usage](../USAGE.md).
>
> This is the design as written before implementation. The [Outcome](#outcome) records
> what shipped and the remaining work.

This design was written from the Sparkles code (`crates/sparkles-core/src/index.rs`,
`vocab.rs`, `sparql/indexjoin.rs`, `sparql/results.rs`, `sparql/ctx.rs`,
`store/partial.rs`), the cold-start section and the loss table of
[BENCHMARKS.md](../benchmarks/synthetic/RESULTS.md#cold-starts), the Linux `madvise(2)`, `mincore(2)`,
`getrusage(2)` and `proc(5)` manual pages, the PAX paper by Ailamaki et al. on the
layout of columns inside a page, the RocksDB and PostgreSQL documentation on block
sizes and on prewarming, and the specs [X01](X01-compression-codecs.md),
[X05](X05-streaming-query-execution.md), [C13](C13-automatic-compaction.md) and
[X06](X06-benchmark-coverage.md). The sources are listed in §14.

## 1. Summary, goals, non-goals

After a restart with an empty page cache, Sparkles answers small lookups slower than
Oxigraph. At 10.5M triples, cold medians from [BENCHMARKS.md](../benchmarks/synthetic/RESULTS.md#cold-starts)
are:

| Query, cold, 10.5M | Sparkles (ms) | Oxigraph (ms) | Ratio |
|---|---:|---:|---:|
| `star-lookup` | 47.8 | 15.7 | 3.05× |
| `values-star` | 12.9 | 4.8 | 2.71× |
| `employee-docs` | 29.3 | 12.8 | 2.29× |
| `path-plus` | 5.3 | 1.9 | 2.77× |

At 1.05M the same queries lose 1.64× to 3.83×, `employee-docs` to Fluree, and Fluree
also wins four small cold scans at 1.05M (`count-all`, `star-join`, `contains` and
`lang-filter`) by 1.15× to 2.64×. Warm, Sparkles wins all of
these. The losses come from the first reads of index blocks and vocabulary data and from
decoding them. Several features already limit those reads (§2). The remaining cost is
not yet measured per query, and the existing switches trade sparse speed against dense
speed for the whole process.

**Goals**

1. Measure, per query, what a cold run reads and decodes, by file and by phase, and
   publish the breakdown for every cold loss.
2. Bring the four cold losses above within 10% of Oxigraph at 10.5M and 1.05M (§9).
3. Remove the process-wide tradeoff between sparse and dense reads: each scan gets the
   read policy that suits it, so that the 1.01B rows of the switch table in
   BENCHMARKS.md are each at least as fast as the better of its two columns.
4. Keep warm performance, index size and load time within 5% of today.

**Non-goals**

- Replacing memory mapping with a buffer pool. Mapping stays; §12 explains.
- Changes to the delta, the WAL or the full-text, vector and spatial indexes.
- Cold performance of a store larger than RAM under sustained load. That belongs to the
  scale work of X08 and X11.
- A new compression codec for index columns. X01 and X11 own codecs. This spec changes
  the unit of compression, not the codec.

## 2. Current read path

These are the parts of the code a cold lookup goes through.

**Permutation files.** `index.rs` writes each of the seven permutations as
`<perm>.dat` and `<perm>.meta`. A block holds up to `BLOCK_ROWS` = 32,768 rows. Each of
its four key columns is delta and zig-zag varint encoded and then compressed with LZ4 as
one frame (`encode_column`), and the columns follow each other in the file. Each block
has a 100-byte metadata record (`META_BYTES`: first and last key, offset, four column
lengths, row count, first row number). `PermIndex::open` reads every record into memory,
so a scan with a bound prefix finds its blocks without reading the data file. At 1.01B
quads the seven permutations have about 216,000 blocks and 21.6 MB of records.

**Decoding.** `BlockCache` keeps decoded columns keyed by permutation instance, block
and column. `get_cols` decodes only the columns in a `ColMask`
(`Optimizations::selective_columns`). `PermIndex::decode_col` asks the kernel for the
column's bytes and those of the block's later columns (`will_need`) and decompresses the
whole column into 32,768 values, even when the scan needs one row.

**Read hints.** Index and vocabulary data are mapped with `MADV_RANDOM` (`map_random`)
when `SPARKLES_IO_HINTS` is on, which is the default, so a page fault reads one page
rather than the device's read-ahead window. Readers then ask for the ranges they need
with `MADV_WILLNEED` in windows of 256 KiB (`will_need`).
`PermIndex::prefetch` asks for the columns of a block before it is decoded. An index join
with between 2 and 16,384 key ranges (`PREFETCH_RANGES`) prefetches all of their blocks
first (`indexjoin.rs`, `prefetch`), so the reads overlap.

**Vocabulary.** `vocab.dat` holds the terms front-coded in blocks of 16 keys
(`FC_BLOCK`), and `vocab.off` the offset of each block. The sparse index `vocab.idx`
holds, in memory, the first key and data offset of every 128th block (`IDX_BLOCKS`), so a
group covers 2,048 terms. `Vocab::find` locates the group from memory, asks for the
whole group's offsets and data once in the life of the mapping (`Sparse::first_hint`),
then binary-searches the group's blocks and scans one. Results of fewer than 256 rows
prefetch the exact front-coded blocks of their terms, and larger ones the groups
(`results.rs`, `prefetch_answer`). Numeric comparisons read 8-byte values from
`vocab.num`.

**Constants.** The planner resolves each constant of a query with `Ctx::intern_key`,
which calls `Snapshot::lookup_key`, one after another. On a cold server each lookup in a
new group waits for that group's read before the next constant is looked up.

**Original ablation.** The measured build used `SPARKLES_IO_HINTS=off` and
`SPARKLES_SPARSE_VOCAB=off` to turn off hints and the sparse index. Turning both on made
sparse lookups 2.4× faster at 1.01B (`entity-facts-1`, 36.0–38.3 ms to 14.6–15.2 ms) and
made `label-regex` (66.4–68.5 ms to 119.5–130.8 ms) and `export-1m` (1,231–1,239 ms to
1,883–1,956 ms) slower, because a dense pass over a random-access mapping loses the
kernel's automatic read-ahead.

## 3. Where the time is likely to go

These are hypotheses for Phase 1 to confirm or reject. None has been measured per query.

1. **Serial constant lookups.** `star-lookup` resolves `ex:worksFor`, `org/7`,
   `foaf:name`, `foaf:age` and `ex:salary`. Each can be in a different vocabulary group,
   and each group is read before the next lookup starts.
2. **Whole-column decodes for a few rows.** Each employee of `org/7` is a subject in a
   different place of SPO. Reading the employee's name, age and salary decodes columns
   of up to 32,768 rows and reads their compressed bytes, where Oxigraph reads a few
   small pages of its RocksDB tables.
3. **Reads after the plan is known.** Index blocks of the first scan are requested only
   when the scan starts, after all constants are resolved.
4. **Result terms.** `prefetch_answer` overlaps the result's term reads, but terms read
   during execution (FILTER on strings, ORDER BY on non-numeric values) are read one
   front-coded block at a time.
5. **Property paths.** `path-plus` expands a frontier per index sweep. Each sweep's few
   keys hit few blocks, so the join prefetch (which needs at least two ranges) may not
   apply, and each block is decoded whole.

## 4. Phase 1: I/O accounting

### 4.1 Counters

A query gets an `IoStats` record in its `Ctx`, filled by the readers:

| Counter | Where it is counted |
|---|---|
| Index columns decoded and their decoded bytes, per permutation | `BlockCache::get_cols` on a miss |
| Index bytes requested with `WILLNEED`, per file | `will_need`, `PermIndex::prefetch` |
| Vocabulary groups hinted, front-coded blocks scanned, `find` calls | `Vocab::find`, `scan_block`, `prefetch_*` |
| Numeric-column pages requested | `numeric::NumColumn::get_many` |
| Major page faults of the query's threads | `getrusage(RUSAGE_THREAD)` before and after each operator on the worker thread, summed |
| Time spent in vocabulary lookups, block decodes and waiting for faults | Timers around the same calls, in the profile mode only |

The counters cost a relaxed atomic add each and are always on. The timers and the fault
counts run only when the request asks for a profile.

### 4.2 Pages actually read

In the profile mode, the reader also records the mapped ranges it touched, and at the
end of the query calls `mincore(2)` on them to count the pages that are now resident.
Compared with a `mincore` taken before the query (on the same ranges, recorded lazily
at the first touch), this gives the pages the query brought in, by file. This is a
diagnostic: `mincore` on large ranges is not free, so it is never on in production.

### 4.3 Surfaces

- `application/x-sparkles+json` gains an `io` object in its metadata when the request
  has `profile=io`, next to `execMs`.
- `scripts/bench-regressions.py --cold --io` requests it for every sample and stores it
  in the record of [X06 §7](X06-benchmark-coverage.md#7-the-result-record).
- The process-wide counters are added to `/$/stats` and to the metrics as
  `sparkles_index_columns_decoded_total`, `sparkles_index_readahead_bytes_total` and
  `sparkles_vocab_groups_read_total`, by dataset.

### 4.4 Deliverable

A table in this spec's Outcome for each cold loss in BENCHMARKS.md at 1.05M and 10.5M:
the time in vocabulary lookups, index reads, decoding and result terms, the pages and
bytes read per file, and the columns decoded. Phases 2 and 3 are ordered by what this
table shows. A hypothesis of §3 that the table rejects removes the fix that depends on
it.

## 5. Phase 2: batching and policy

### 5.1 Batched constant resolution

Before the planner resolves any constant, it collects every IRI and literal key of the
algebra (patterns, VALUES, FILTER constants, graph names) and calls a new
`Vocab::prefetch_keys(&[&[u8]])`. With a sparse index, it finds each key's group in
memory and asks for every group not yet hinted, in one pass over sorted groups, then
returns. The lookups that follow find their pages arriving together. The delta
vocabulary is in memory and needs nothing. `Ctx::intern_key` is unchanged.

The batch skips a vocabulary without an in-memory sparse index, such as a historical
read whose memory budget cannot hold it.

### 5.2 Plan-time prefetch

Once the join order is chosen, the executor knows the first scan's permutation and bound
prefix. It asks for that scan's blocks (`PermIndex::prefetch` over
`block_range(prefix)`, the columns of the scan's mask) before it builds the operators.
For a star joined on the first scan's subjects, the existing join prefetch then covers
the later scans. The lower bound of two ranges in `indexjoin.rs`'s `prefetch` stays for
the join, and the first scan's single range is covered by this step.

### 5.3 Read policy per scan

A new `ReadPolicy` is chosen per scan and per vocabulary pass:

| Policy | Chosen when | Index reads | Vocabulary reads |
|---|---|---|---|
| `Sparse` | The scan's estimated rows are less than an eighth of a block, or it is a join probe with fewer keys than blocks it touches | Request only the needed columns (or segments, §6) of each block | Request the exact front-coded blocks |
| `Dense` | An export, a full scan, a scan whose estimate covers most of its blocks, a regex or `CONTAINS` over a vocabulary range | Request ahead in a sliding window of 4 MiB per stream, refilled when half is consumed | Request ahead in the same window over `vocab.dat` and `vocab.off` |

The mappings stay `MADV_RANDOM`. A dense reader does its own read-ahead with
`MADV_WILLNEED`, so concurrent sparse and dense queries on the same file do not change
each other's mapping advice. The window size is swept in Phase 2 (1, 4 and 16 MiB) at
10.5M and 1.01B.

`Vocab::ahead_for` already turns read-ahead on for dense sorted id passes. The policy
moves that choice to the planner for the scans that know their density, and keeps
`ahead_for` as the fallback when no policy is given.

`SPARKLES_IO_HINTS` remains for the comparison in item 573. Item 513 removed
`SPARKLES_SPARSE_VOCAB` after the sparse-index measurements.

### 5.4 Terms read during execution

An operator that needs the keys of many ids before it can continue (a string FILTER over
a column, an ORDER BY on strings, `GROUP_CONCAT`) calls `prefetch_terms` or
`prefetch_sorted` on the ids of its input batch before it decodes the first, in the way
`exec.rs` already does for some sorts. Each such call site gets a flag in
`Optimizations` so it can be measured on and off.

## 6. Phase 3: segmented blocks

### 6.1 Layout

A block keeps its 32,768 rows and its metadata record. Its data becomes a sequence of
*segments* of `SEG_ROWS` rows (1,024 proposed, swept from 512 to 4,096). Within a
segment, the four columns are encoded as today (delta and zig-zag varints, LZ4) and
stored one after another, so the rows of one segment are contiguous on disk, as in the
PAX layout. Deltas restart at each segment.

A new file `<perm>.seg` holds, for each block, a directory: per segment, its first key
(32 bytes) and the compressed length of each of its four columns (4 × 4 bytes). That is
48 bytes per segment and 1.5 KiB per full block. The file is mapped with `MADV_RANDOM`.
An offset table of one `u64` per block, at the start of `<perm>.seg`, locates each
block's directory. At 1.01B quads that table is 1.7 MB and is read into memory at open
with the metadata. The directories stay on disk.

The metadata record gains a format flag, so a generation written before this phase is
read as today and needs no rewrite. `sparkles check` verifies the directories against
the data. The builder (`PermWriter::flush_block`) writes segments when the generation
format is new, and `PermWriter::push_raw`, which partial compaction uses to copy
unchanged blocks (`store/partial.rs`), copies the block's directory with its bytes.

### 6.2 Reads

- **Point and short-range reads** (`Sparse` policy, and `count_between` at a block's
  edge): find the block in memory, read its directory (usually one page), find the
  segments that can hold the range by their first keys, request those segments' bytes,
  and decode only them. A lookup that hits one segment reads about 1/32 of a block.
- **Long ranges and full blocks** (`Dense` policy): request the block's whole byte range
  and decode all segments. The decoded result is the same `Block` of four columns.
- **Column masks.** A segment stores its columns separately, so a scan that needs two
  of four columns still decodes two. It reads all four columns' bytes of the segments
  it visits, since they are contiguous. Phase 3 measures whether that costs dense scans
  more than 5%. If it does, the dense path reads only the columns it needs, at the cost
  of one request per column per segment.

### 6.3 Cache

`BlockCache` keys become (permutation instance, block, column, segment), where a
segment index of `u16::MAX` means the whole column, so a full-block decode and a
segment decode never shadow each other. A full decode that finds some segments cached
decodes only the rest and assembles the column. The weigher is unchanged.

### 6.4 Costs to measure

- Index size: smaller LZ4 frames and restarted deltas compress worse. Target: no more
  than 5% growth at 10.5M and on DBpedia, directories included.
- Build time: no more than 5% slower loads.
- Warm decoding: a warm full-block scan decodes 32 frames instead of one per column.
  Target: within 5% on the warm suite.

### 6.5 Revised design

This section was written on 2026-10-23 after the profile of the remaining cold gaps, and
it replaces §6.1 to §6.3 where they differ. It keeps each column contiguous instead of
the PAX order of §6.1, because every reader in the engine asks for columns by mask, and a
dense scan or a column-masked scan then reads the same bytes as before.

**Layout.** A block keeps its 32,768 rows, its metadata record and its four columns in
the order they have today. Each column is now a run of independent LZ4 frames, one per
segment of `SEG_ROWS` consecutive rows, and the zig-zag deltas restart at 0 at the start
of every segment. A column's `col_len` in the metadata record is still its total
compressed length, so read-ahead, prefetch and partial compaction see the same byte
ranges. A new file `<perm>.seg` starts with a 16-byte header, the magic `SPKSEG01` and
the segment size, and then holds one 48-byte entry per segment for every block in block
order. An entry is the segment's first key and the compressed length of its frame in
each of the four columns. The entries of block `b` start at a position computed at open
from the row counts of the blocks before it, so the file needs no offset table and the
in-memory index grows by one integer per block. The file is mapped with `MADV_RANDOM`,
and a directory of at most 16 MiB is read ahead once at open with `MADV_WILLNEED`. At
10.5M triples a permutation's directory is about 250 KiB, and reading it whole removed the
major faults that a binary search otherwise takes on a cold process.

**Segment size.** The writer uses 2,048 rows. The `.seg` header records the size, so a
later build can write another size without a format change, and the reader accepts any
size from 512 to 4,096 rows that divides the block. A sweep at 10.5M re-encoded every
permutation and counted its bytes with the directory. Against the unsegmented layout,
512 rows gave 110.6%, 1,024 rows 105.9%, 2,048 rows 103.3% and 4,096 rows 101.9%.
Smaller frames compress worse, and each restarts its deltas and adds a directory entry.
2,048 rows is the smallest size within the 5% size target of §6.4, and a point lookup
then decodes 16 KiB per column instead of 256 KiB.

**Decoder entry points.** `PermIndex::decode_segment(b, c, s)` decodes one frame into a
column of at most `SEG_ROWS` values. `PermIndex::decode_col(b, c)` decodes every frame
of the column into one buffer of the block's rows, so a full-column reader gets the same
`Col` as before. A frame that is shorter or longer than its directory says, or that
decodes to the wrong number of values, is a corruption error and never a panic.

**Reads.** One decision chooses between a whole column and segments, for a reader of
the rows of block `b` in a key range. It reads whole columns when the generation is not
segmented, when the range covers the whole block, when the cache already holds the
columns whole, when the range spans more than a quarter of the block's segments, or
when the block is marked dense. Each block counts the segments decoded from it one by
one, and the block is marked dense when that count reaches a quarter of its segments.
The join prefetch also marks a block dense when its ranges together span more than a
quarter of the block's segments. A query that touches most of a block through many small
ranges then pays one whole read instead of many small reads with their own page faults.
A property path walk marks every block of its predicate's rows dense once it has reached
two nodes per block, because a walk that wide meets most of those blocks again.
Otherwise it reads the segments whose first keys can hold the range, found by a binary
search in the block's directory. The range scan (`for_each_key_range_masked`), the
counts of edge blocks (`count_between`), the full-key test (`contains`), the index-join
reader (`read_ranges_gallop`) and the join prefetch all use this decision, so the
prefetch decodes the same segments that the reader then finds in the cache. A reader of
segments gets a `Block` that holds one segment, with row numbers relative to it. Range
scans therefore pass one segment at a time to their callback, and the index-join reader
moves from one segment to the next when a range continues past the end of a segment.
It keeps the segment it holds while the next range starts in it, so keys that lie close
together cost no search of the directory. When a segment misses the cache on a cold
process, the reader asks the kernel for that segment's frames in every column the reader
needs in one batch of hints, before it decodes the first one.

**Dense scans.** A whole block, and every reader that asks for whole blocks by number
(sorted scans, the streaming scan cursor, sampling, the reasoner, exports), decodes the
whole column from its frames. The work per value is unchanged, and the extra cost is
one LZ4 frame start and one varint restart per 2,048 rows.

**Cache.** A cached column is keyed by the permutation instance, the block, the column,
the namespace and the segment. The segment takes the low seven bits of the block field,
where 0 means the whole column, so a whole column and a segment never shadow each other.
The weigher counts each entry's decoded bytes as before. A reader of a few rows uses a
block's whole columns when the cache holds them, because cutting a segment out of them
on every request costs more than reading them in place.

**Format.** Generations written by this build have index format 3, registered in the
format table of X12. The reader opens formats 2 and 3. A format 2 generation is read as
before, and the next compaction writes format 3. A partial compaction that copies a
block from a format 2 generation into a format 3 one decodes and re-encodes it, and one
that copies from format 3 copies the block's bytes and its directory entries. A build
that reads only format 2 refuses a format 3 generation by the check of `meta.json` it
already has. A compaction writes the new generation in a directory of its own and
switches to it in one step, so a crash leaves the old generation in use and never a
half-converted one.

## 7. Phase 4: optional prewarm

A server can record, at shutdown and every few minutes, which vocabulary groups and
index blocks its block cache and lookups used, as a list of ranges per file in the
dataset directory. With `--prewarm`, a start reads those ranges in the background after
it is ready, as PostgreSQL's `pg_prewarm` does with its auto-prewarm worker. It is off by
default. A cold benchmark runs with it off, and a separate row reports it on, with the
time to ready unchanged and the background read time stated.

## 8. Architecture

| Area | Files and types | Change |
|---|---|---|
| Accounting | `sparql/ctx.rs` (`Ctx`, `Optimizations`), `index.rs` (`BlockCache`, `will_need`), `vocab.rs` | `IoStats`, counters, profile mode |
| HTTP | the query handler and `application/x-sparkles+json` writer in `sparkles-server` | `profile=io` and the `io` metadata |
| Metrics | `sparkles-server/src/obs.rs` | Three counters by dataset |
| Batched constants | `vocab.rs` (`Vocab::prefetch_keys`, `Sparse`), the planner's entry in `sparql/mod.rs` | Collect and hint keys before resolution |
| Plan-time prefetch | `sparql/indexjoin.rs`, `sparql/exec.rs` | First-scan prefetch |
| Read policy | `index.rs` (`PermIndex` readers, `for_each_key_range_*`), `vocab.rs` (`get_sorted_with_ahead`, `ahead_for`), `sparql/plan.rs` estimates | `ReadPolicy` passed to readers, sliding window |
| Segments | `index.rs` (`PermWriter`, `PermIndex`, `BlockMeta`, `decode_col`), `builder`, `store/partial.rs`, `store/compaction.rs`, `check.rs` | `<perm>.seg`, segment decode, cache key |
| Prewarm | `store.rs` open and close, `sparkles-server` CLI | Range lists, background reader |

No public Rust API changes except new `Optimizations` fields and the `profile=io`
request parameter.

## 9. Targets

Measured with `scripts/bench.sh --mode cold` (median of 3 per query, as published), and
with `bench-regressions.py --cold` (7 samples) for the A/B gates, on `forge`.

| Query, cold | 1.05M target (ms) | 10.5M target (ms) | Basis |
|---|---:|---:|---|
| `star-lookup` | ≤ 16.4 | ≤ 17.3 | 1.1 × Oxigraph (14.9, 15.7) |
| `values-star` | ≤ 6.1 | ≤ 5.3 | 1.1 × Oxigraph (5.5, 4.8) |
| `employee-docs` | ≤ 11.2 | ≤ 14.1 | 1.1 × the faster engine (Fluree 10.2, Oxigraph 12.8) |
| `path-plus` | ≤ 2.1 | ≤ 2.1 | 1.1 × Oxigraph (1.9, 1.9) |

Other gates:

1. The 1.05M cold scans Fluree wins (`count-all`, `star-join`, `contains`,
   `lang-filter`) are reported. Matching Fluree on them is a stretch target, not a gate.
2. At 1.01B, `entity-facts-1` stays at or below 15.2 ms, `label-regex` at or below
   68.5 ms and `export-1m` at or below 1,239 ms, cold.
3. No cold query that Sparkles wins today becomes more than 5% slower.
4. Warm: the 28-query suite at 1.05M and 10.5M within 5% per query on the median
   (`bench:remote --executor boat:bx_ID` for the screen, forge for the result).
5. Index size and load time within 5% at 10.5M and on DBpedia (Phase 3).

A competitor's cold figures are re-measured in the same refresh (X06 §8), so the targets
move with them.

## 10. Phases

| Phase | Content | Size | Gate |
|---|---|---|---|
| 1 | §4: counters, profile mode, metrics, the breakdown table | S | A1, A2 |
| 2 | §5: batched constants, first-scan prefetch, per-scan read policy, execution-time term prefetch | M | A3–A6 |
| 3 | §6: segmented blocks, cache keys, partial compaction, check | M–L | A7–A9 |
| 4 | §7: prewarm | S | A10 |

Phase 3 starts only if the Phase 2 results leave any of the four targets unmet and the
Phase 1 breakdown attributes the remainder to block reads or decoding.

## 11. Acceptance examples

- **A1 — Breakdown.** A cold `star-lookup` at 10.5M with `profile=io` reports the
  vocabulary groups read, the index columns decoded per permutation and the bytes
  requested per file, and the sum of the phase timers is within 10% of `execMs`.
- **A2 — Counter cost.** With the counters on and the profile mode off, the warm suite is
  within 2% of a build without them.
- **A3 — Batched constants.** A query with five constants in five different vocabulary
  groups issues its five group hints before the first `find`, and the cold time of the
  constant resolution falls by at least half against Phase 1 at 10.5M.
- **A4 — First-scan prefetch.** A cold `employee-docs` requests the first scan's blocks
  before its operators are built, visible in the profile's order of events.
- **A5 — Dense policy.** `export-1m` at 1.01B, cold, with hints on, takes no longer than
  with hints off (1,231–1,239 ms), and `entity-facts-1` stays at or below 15.2 ms in the
  same build.
- **A6 — Concurrent policies.** A dense export and 16 cold point lookups on the same
  store run together. Neither changes the other's mapping advice, and the lookups'
  median is within 10% of running alone.
- **A7 — Segment reads.** A cold point lookup on a segmented generation decodes one
  segment per column it needs, and reads less than a quarter of the block's bytes.
- **A8 — Format compatibility.** A store built before Phase 3 opens and answers the
  suite identically. After a compaction, the new generation is segmented, and `sparkles
  check` passes on both. A partial compaction copies segmented blocks with their
  directories.
- **A9 — Size and build.** Index size and load time stay within 5% at 10.5M and on
  DBpedia.
- **A10 — Prewarm.** With `--prewarm`, the server is ready as fast as without it, and a
  cold `star-lookup` issued 5 s after start runs at its warm time.

## 12. Rejected alternatives

- **Smaller blocks.** Cutting `BLOCK_ROWS` to 1,024 would give a point lookup the same
  read size as a segment, but the in-memory metadata grows with the block count: at
  1.01B quads, from 21.6 MB to about 690 MB. Segments keep the in-memory records per
  32,768 rows and move the finer directory to disk.
- **A buffer pool with `pread` instead of mapping.** It would give exact control of reads,
  but it means a second cache next to the page cache, copies, and a rewrite of every
  reader. The policy and segments get the read sizes right with the mapping kept.
- **`MADV_SEQUENTIAL` on ranges for dense scans.** Mapping advice is state of the
  mapping, shared by every query on the file. A dense query would change what a
  concurrent sparse query reads. Explicit `WILLNEED` windows have no shared state.
- **`MADV_NORMAL` by default and hints only for sparse reads.** This is the state before
  the hints were added, and BENCHMARKS.md measured it as slower for sparse lookups at
  every scale.
- **Turning the hints off when a query is estimated dense.** The switch is per process
  and per mapping. A per-scan policy reaches the same result without the switch.
- **Loading the whole vocabulary offset file into memory.** `vocab.off` is 8 bytes per
  16 terms. At 1.01B quads it is far larger than `vocab.idx`, and the sparse index
  already narrows a lookup to one range of it.
- **Prewarm on by default.** It reads data a restarted server may never need and hides
  the cold cost in benchmarks. It stays opt-in.

## 13. Open questions

1. The segment size. 1,024 rows is a guess from the 4 KiB page and the observed column
   sizes. Phase 3 sweeps it.
2. Whether `<perm>.seg` is a separate file or a footer in `<perm>.dat`. A separate file
   keeps old readers simple and partial compaction's copy straightforward.
3. Whether the sliding window should adapt to the device (larger on network block
   storage, X06 §10).
4. Whether the read policy belongs in the query plan explanation that C18 shows users.
5. Whether `getrusage(RUSAGE_THREAD)` is precise enough under the rayon pool, or the
   profile mode should run the query on one thread.

## 14. Sources

- A. Ailamaki, D. J. DeWitt, M. D. Hill and M. Skounakis, "Weaving Relations for Cache
  Performance", VLDB 2001, for the PAX layout of columns inside a page.
- The Linux manual pages `madvise(2)`, `mincore(2)`, `getrusage(2)` and `proc(5)`.
- The RocksDB documentation on block-based tables and block size, for the small read
  unit of an LSM store such as Oxigraph's.
- The PostgreSQL documentation of `pg_prewarm` and its auto-prewarm worker.
- [BENCHMARKS.md](../BENCHMARKS.md), sections "Cold starts" and "Known tradeoffs".
- The Sparkles code named in §2 and §8, and the specs X01, X05, X06 and C13.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`X07-cold-sparse-reads.md`](X07-cold-sparse-reads.md), written on
  2026-10-12 independently from:
  - the Sparkles code (`index.rs`, `vocab.rs`, `sparql/indexjoin.rs`,
    `sparql/results.rs`, `sparql/ctx.rs`, `store/partial.rs`) and the cold-start section
    of BENCHMARKS.md;
  - the Linux manual pages `madvise(2)`, `mincore(2)`, `getrusage(2)` and `proc(5)`;
  - Ailamaki et al., "Weaving Relations for Cache Performance" (VLDB 2001);
  - the RocksDB documentation on block-based tables and the PostgreSQL documentation of
    `pg_prewarm`, read for design ideas only. No source code of these projects was read;
  - the specs X01, X05, X06 and C13.
- **Implementation:** Phases 1 to 4 are built in the Sparkles code from this spec. The
  prewarm of Phase 4 follows the behaviour that the PostgreSQL documentation describes for
  `pg_prewarm` and its auto-prewarm worker, and no PostgreSQL code was read. It uses the
  `mincore(2)`, `posix_fadvise(2)` and `setpriority(2)` calls of the existing `libc`
  dependency. No new dependency was added. `memmap2`, `lz4_flex` and `quick_cache` were
  already in the tree.
- **Rejected** (spec §12):
  - smaller index blocks;
  - a buffer pool with `pread` instead of memory mapping;
  - `MADV_SEQUENTIAL` on ranges for dense scans;
  - `MADV_NORMAL` by default with hints only for sparse reads;
  - turning the process-wide hints off for queries estimated dense;
  - loading the whole vocabulary offset file into memory;
  - prewarm on by default.

## Outcome

Phases 1 to 4 are built, and the four cold targets of §9 are met. The
[Phase 3 decision](#phase-3-decision) records why Phase 3 was started,
[Phase 3 results](#phase-3-results) records how it landed, and
[Phase 4 and the join read](#phase-4-and-the-join-read) records the prewarm and the
removal of the cold cost that format 3 added to `star-join`.
[First request after a start](#first-request-after-a-start) records how the last target,
cold `path-plus`, was met, and [Dense reads at 1.01B](#dense-reads-at-101b) records gate
A5 and the window sweep.

### What was built

Phase 1 adds per-process I/O counters in `ioacct.rs`, a profile mode that times the
phases of one query and records a page-residency sample, and the request
parameter `profile=io`, which puts the profile in the native JSON metadata. Three
process-wide metrics (`sparkles_index_columns_decoded_total`,
`sparkles_index_readahead_bytes_total` and `sparkles_vocab_groups_read_total`) and an
`io` object in the metrics JSON expose the counters. The metrics are per process and
not per dataset, which deviates from §4.3, because datasets can share one block cache.
Counter deltas use a snapshot taken at the start of the query and can be attributed to
one query only when no other query runs on the process. Page observations remain a
best-effort sample.

Phase 2 added the following read optimizations. The original measurements selected
them with four `Optimizations` flags and set the read window with
`SPARKLES_READ_WINDOW_KB`. Item 513 moved prefetch and parallel decode overrides to
tests and fixed the `ReadAhead` and vocabulary window target at 4 MiB.

* `prefetch_constants` visits the constants of the algebra (`sparql/constkeys.rs`) and
  hints their vocabulary groups through `Vocab::key_prefetch` before the planner resolves
  any of them. A warm constant skips the search. Each vocabulary with a sparse index keeps
  a direct-mapped table of 1,024 key hashes (8 KiB) of keys whose group was asked for, and
  a key found there costs a hash and a load. A collision can only skip a hint, since the
  lookup asks for its own group. Before this, the warm prefetch cost about 6 thousand
  instructions on values-star.
* `prefetch_first_scan` requests the blocks of leaf scans of at most 64 blocks at the
  end of planning. A count over the whole index and a plan-time decode were removed from
  this step after they cost 7 ms at 1M.
* The read policy is a `ReadAhead` window owned by each scan pass and each cursor, not a
  process-wide switch. The first request is about 1 MiB and the window doubles to a
  target of 4 MiB. No code calls
  `madvise` on the mapping after it is opened, so one query's policy cannot change
  another's. This replaces the single block-count threshold of §5.3, on the advice of a
  review that found cursors, index joins and key probes also read blocks directly.
* `prefetch_terms` resolves the terms of a table of 2 to 4,095 rows in one pass, and the
  native JSON writer prefetches the terms of its answer.

One addition goes beyond the spec. `parallel_decode` decodes the columns that an index
join or a scan has requested on a pool of its own, when at least 16 distinct missing
columns fit the decoded cache capacity. The pool skips read-through caches. It helps star-lookup and employee-docs
and is off for smaller requests, where it was slower.

Optional parallel warmup now checks request cancellation and deadlines during candidate
enumeration and before each column decode, then checks again after the last in-flight
work finishes. Join prefetch checks while traversing ranges and blocks and propagates
these failures. An already-started column decode may finish. Optional decoder errors
remain deferred to the consuming reader.

A warmup runs only when its distinct missing columns fit the decoded cache byte capacity.
Each column contributes its actual row count times eight bytes, with a minimum weight of
one, so partial final blocks use their smaller weight. Cached columns add no new budget.
An oversized request discards its entire candidate set before decoding and retains no
further candidates, while the normal reader still consumes the requested columns. This
is an admission estimate rather than a reservation against other cache users or eviction.
Focused regressions cover cancellation within one pool wave, an expired deadline with no
decodes, a final cancellation check, oversized requests, selectivity, duplicates, partial
tails, cached columns and read-through caches. These correctness checks establish no
performance result. The [corrected-source measurements](#corrected-source-measurements)
below cover the integrated code.

Read-ahead now keeps actual advised compressed-byte coverage separately from examined
cached blocks. Eager and both cursor consumers use current-block fallback advice if a
skipped cached column is later evicted. Consumed coverage is pruned, and a refill charges
old unconsumed advice, unneeded intermediate columns and coalesced gaps against its
target. It permits at most one next-block extension with a bridged gap of at most 64 KiB.
A separate examined-span cap bounds traversal through cached or empty spans without
claiming they were hinted. Repeated calls at one position add no window. The bound is
on requested coverage rather than physical device I/O. Default, disabled and small-window
configuration tests retain the same scan-answer assertions.

Coverage lookup uses the sorted intervals to stop at the first future interval beyond
the required start. It retains complete-span containment and consumed-prefix pruning.
A 128-block mixed-cache regression counts actual interval comparisons against a linear
pass bound. Eviction regressions independently check the complete union of attempted
advice over a needed compressed column larger than 128 KiB, with payload and miss checks
in eager, shared cursor, owned cursor and zero-projection count paths. Partial-prefix
advice fails these assertions even when synchronous reads still decode the right data.
These are algorithmic and coverage checks, not new latency measurements.

Vocabulary profiling now records mapped offset pages before loading their values,
including offset reads made while preparing advice or probing a block's first key.
Ordinary and fallible bulk decoding record front-coded data before reconstruction and
count each traversed block once, independently of advice. Isolated tests cover disabled
hints, disabled automatic look-ahead, advice issued before the profile, partial blocks,
invalid IDs and early callback or reservation errors. A Linux test evicts only a private
file's offset pages and independently checks a middle page with `mincore` before lookup.
The profile then reports that page absent before the read and resident afterward.
These checks establish no speed result.

Profile lifetime transitions now share the page and event state lock. The first start
initializes that state before publishing profiling as enabled. The last drop disables
profiling and completes cleanup before a new epoch can start. Overlapping profiles
retain their shared process-wide observations. Isolated tests pause the actual first
start and last drop transitions and verify initialization ordering, preservation of a
new epoch's observations and preservation while another profile remains alive. The
read path still checks an atomic flag without acquiring this lock when profiling is
disabled. These correctness checks do not establish the counter-cost performance gate.

The shared profiling epoch now retains at most 65,536 distinct file, mapping and page
entries, keeping the first pages observed. Duplicate observations do not consume another entry.
`pagesTruncated` records an actual omission from this inventory or the per-range cap
and remains set across overlapping profiles until the epoch resets. A false flag does
not promise complete coverage. Process snapshots omit it. The page snapshot and flag
are read under the same state lock, and report scratch storage is bounded by the sample.
The inventory and existing 512-event log add bounded shared allocation outside any one
query's grant. No exact RSS or counter-cost result is claimed.

All page fields describe the retained sample. The additive touched and before/after
resident counts are lower bounds on the corresponding full observed-set counts.
`broughtIn` remains the nonnegative difference of sample resident counts. Eviction means
it is not a lower bound on the full-set delta or a physical-I/O measure. Isolated guards
cover 65,537 small observations, exact saturation, duplicate-only touches, multiple
mappings and files, clipped and partial ranges, shared overlapping quotas and fresh
epoch reset. The original lifecycle ordering tests remain in place.

Numeric profiling now observes mapped kind, rank and value ranges before loading them.
Single and bulk value reads share the same accessor. Resident head copies do not add
mapped observations, and actual-read observation neither issues advice nor changes the
numeric advice counter or hint bits. Isolated exact-page guards cover hints off, normal
hints, hints issued before profiling, resident and mapped heads, empty and duplicate
inputs, unknown and non-numeric kinds, segment gaps and partial tails. A private cold
numeric value page is independently nonresident before access and resident afterward.
A FILTER/BIND guard retains the original noncanonical literal identity while the context
uses its numeric value. File bytes, layout and error behavior remain unchanged. These
checks establish no numeric performance or counter-cost result.

### Phase 1 breakdown

These are server-reported times from a cold `profile=io` request on the Namespace
instance described below, the median of 3 runs, in ms. The "Phase 1" rows turn off
every Phase 2 flag and `SPARKLES_READ_WINDOW_KB`, so they show the read path before
Phase 2. Decode is the CPU time summed over the threads that decode, so with the pool it
can exceed the execution time.

| Query | Size | Variant | Plan | Exec | Total | Columns | Decoded MB | Decode | Vocabulary lookup |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| `star-lookup` | 10.5M | Phase 1 | 1.5 | 19.1 | 29.6 | 146 | 38.3 | 16.7 | 0.1 |
| `star-lookup` | 10.5M | Phase 2 | 1.8 | 10.0 | 12.1 | 146 | 38.3 | 30.5 | 0.0 |
| `employee-docs` | 10.5M | Phase 1 | 1.1 | 6.4 | 8.0 | 96 | 25.2 | 6.0 | 0.0 |
| `employee-docs` | 10.5M | Phase 2 | 1.7 | 4.8 | 6.9 | 96 | 25.2 | 14.7 | 0.0 |
| `values-star` | 10.5M | Phase 1 | 1.5 | 0.5 | 2.5 | 12 | 3.1 | 1.0 | 0.0 |
| `values-star` | 10.5M | Phase 2 | 1.4 | 0.5 | 2.2 | 12 | 3.1 | 1.1 | 0.0 |
| `path-plus` | 10.5M | Phase 1 | 0.2 | 0.7 | 1.0 | 4 | 1.0 | 0.5 | 0.0 |
| `path-plus` | 10.5M | Phase 2 | 0.3 | 1.1 | 1.6 | 4 | 1.0 | 0.9 | 0.0 |
| `star-lookup` | 1.05M | Phase 1 | 1.9 | 3.4 | 6.2 | 57 | 14.0 | 4.2 | 0.0 |
| `star-lookup` | 1.05M | Phase 2 | 1.7 | 3.7 | 5.6 | 57 | 14.0 | 4.0 | 0.0 |
| `employee-docs` | 1.05M | Phase 2 | 1.1 | 1.8 | 3.3 | 29 | 7.6 | 2.1 | 0.0 |
| `path-plus` | 1.05M | Phase 2 | 0.2 | 1.2 | 1.5 | 8 | 2.1 | 1.0 | 0.0 |

The hypotheses of §3 come out as follows.

* Serial constant lookups are not a large cost. The vocabulary lookup timer reads 0.1 ms
  or less at both sizes on Namespace, and 2 to 4 ms on a slower laptop before batching.
  Batching still removed the serial reads, which matters on a slower device.
* Whole-column decoding for a few rows is the dominant cost of the sparse queries. A
  `star-lookup` at 10.5M decodes 146 columns of 32,768 rows, which is 38 MB from 5.6 MB
  of compressed data, to return a handful of rows. Decoding is 16.7 of its 19.1 ms of
  execution in Phase 1.
* A planner-time decode of about ten columns ran serially before the first scan was
  hinted. It was removed.
* The result terms of the native JSON writer looked slow (11 ms at 10.5M on the laptop)
  because the writer did not prefetch them. That is fixed.

### Historical gate results

The historical cold numbers come from a Namespace instance (AMD EPYC, 8 vCPU, 16 GB, Linux
7.1.4) with the page cache dropped before every request, a fresh server for each request
and the median of 11 requests, unless stated. The data comes from `scripts/gen-data.py` with 100,000, 1,000,000 and 10,000,000 people
(1.05M, 10.5M and 105M triples). Namespace runs these queries about 1.5 to 2 times faster than the
forge host of BENCHMARKS.md, so the absolute targets of §9 cannot be judged here.

Median request time through HTTP, in ms, base commit `899fb251` against the historical
final build. The figures in parentheses are the minima.

| Query, cold | 1.05M base | 1.05M final | 10.5M base | 10.5M final | 105M base | 105M final |
|---|---:|---:|---:|---:|---:|---:|
| `star-lookup` | 7.3 (6.2) | 7.9 (6.6) | 33.1 (25.2) | 25.0 (18.2) | 21.9 (16.5) | 14.4 (11.9) |
| `employee-docs` | 6.4 (5.3) | 6.2 (4.5) | 23.9 (17.4) | 23.3 (12.5) | 20.2 (17.8) | 13.0 (10.2) |
| `values-star` | 4.9 (4.0) | 4.3 (3.4) | 17.1 (3.3) | 11.6 (3.4) | 5.0 (4.3) | 4.3 (3.5) |
| `path-plus` | 3.6 (3.1) | 3.7 (2.7) | 2.7 (2.2) | 2.5 (2.1) | 1381 (1343) | 1383 (1267) |

An earlier, quieter run on the same instance, with the build before the last two
commits, measured 10.5M `star-lookup` at 24.6 and 14.5 ms and `employee-docs` at 12.8
and 8.8 ms for base and final. The medians of the table above are noisier because other
tenants shared the host, so the ratios are the reliable part. At 10.5M `star-lookup`
falls by about 25% to 40%, and at 105M by 34% to 42%, and `employee-docs` at 105M falls by 36%.
Nothing improves at 1.05M, where a lookup decodes 57 columns in about 4 ms and the fixed
cost of a request is a larger share. `path-plus` is unchanged, because its 1 to 2 ms of
decoding of one block is all that Phase 2 can reach.

* **A1 holds for the Phase 1 read path.** A cold `star-lookup` reports 146 columns
  decoded by permutation (132 in SPO), the bytes requested per file and the vocabulary
  groups hinted. Decode, index wait, vocabulary read and lookup add up to 17.4 ms, which
  is 91% of the 19.1 ms of execution. With the decode pool the phases overlap, so the
  timers sum to more than the execution time.
* **A2 holds.** With the counters on and no profile, the warm suite at 1.05M ran 27
  queries on one pinned CPU, 6 rounds of A, B, B, A, and the geometric mean of the server
  execution time was 0.985 of base. The largest slowdown was 2.5% on `types-grouped`,
  which takes 17 µs. A first version of the counters slowed dense vocabulary scans by 10%
  to 20% through one shared atomic that every scanned block updated. The vocabulary
  block and lookup counters now count only while a profile is alive, as the
  [I/O profile](../API.md#the-io-profile) documents.
* **A3 holds.** The batched hints for a query's constants are issued before the first
  `find`, and the lookup timer falls from 2.0 to 3.9 ms to 0.1 ms or less.
* **A4 holds.** The event log of a cold `employee-docs` shows `planned`, then `scans
  prefetched`, then `executed`.
* **A5 is not measured.** It needs the 1.01B store, which was not available. At 105M, with
  hints on, the dense queries are within 3% of base on `contains`, `lang-filter` and
  `regex-iri`. `export-500k` at 105M was 6% slower at the median over 21 runs
  (167.6 against 178.1 ms) and 2% slower at the minimum. The repeat with
  `prefetch_constants`, `prefetch_first_scan`, `prefetch_terms` and `parallel_decode`
  disabled showed the same slowdown while `ReadAhead` and the vocabulary window changes
  remained active. That ablation was incomplete, and the cause remains unresolved.
* **A6 holds.** Sixteen concurrent cold point lookups on 10.5M took a median of 5.4 ms
  next to a running `export-500k` and 6.8 ms alone, against 6.1 and 8.4 ms for base.
  The lookups are not slower with the export running, partly because the export warms
  the pages they use. No code changes the mapping advice of a store after it opens.

The 1.05M cold scans that Fluree wins improved at the median by 8% to 16%
(`contains`, `lang-filter`, `count-all`, `star-join` and `range-topk` ran at 0.84 to
0.92 of base). They remain a stretch target.

### Targets

The targets of §9 can be confirmed only on forge. Scaling the base of Namespace to
forge by the ratio of their `star-lookup` and `path-plus` base times, `star-lookup` at
10.5M lands near 28 ms against a target of 17.3 ms, and `path-plus` near 5 ms against
2.1 ms. These are estimates and say that both targets are probably unmet. `values-star`
and `employee-docs` land near their targets and cannot be called either way. Oxigraph
does not run on the instance, so the same-host comparison was not made.

### Warm-path counts

The Namespace screen flagged `employee-docs`, a query of 76 µs, at 8.5 µs slower than
the base. Counting the work of a warm run on the base and on the integrated branch, with
the same 60,000-person store and a server that runs with `--timeout 600`, explained the
gap. A warm query made 143 request checks against 19 on the base, 44 decoded-cache peeks
from `has_cols` against 16, and 12 further peeks from the join warm-up. It made no
`madvise(WILLNEED)` call on either build. Each check reads the clock when the request has a
deadline. The checks came from the per-range and per-block checks of the join prefetch,
and the peeks from block hints that were repeated on every warm pass. Switching the four
flags off and setting the window to zero did not restore the base counts, because those
paths are not behind a flag. A flag ablation therefore cannot isolate this cost.

The corrected branch checks the request once per 1,024 ranges and blocks in a join
prefetch. A pass consults its read-ahead window only at a block the cache lacks. The
plan-time scan hints use the columns the reader decodes, skip a scan whose first block
is cached, and skip a scan under a `LIMIT`. The constant collector runs only with a sparse
index and caps its keys at 4,096. A small FILTER table hints numeric pages without reading
values. The decode pool starts on first use, and a request may add at most an eighth of
the cache. `profile=io` needs the `metrics` permission, because the counters cover the
whole process. A test now fails if a warm repeat of the join, the predicate scan, the
range top-k or a `LIMIT 1` scan issues a read hint, and counter tests fail if the request
checks, the read-ahead calls or the value reads of a warm query grow.

The counter tests measured these changes. A prefetch of 1,000 ranges made 1,004 request
checks before and at most 4 after. A warm predicate scan issued 4 `WILLNEED` requests for
425,181 bytes before and none after. A second warm pass over 8 blocks made 8 read-ahead
calls before and none after. The prefetch of a small FILTER table made 3 `get_many`
calls before and none after.

### Warm cost on forge

The instruction count described under the remaining measurements ran on forge on
2026-10-16, with the server pinned to one performance core and the client on another.
At `81afe624`, `employee-docs` took 2.4% more instructions per request than the base.
Two causes made up most of the difference. Every answer of fewer than 256 rows collected,
sorted and deduplicated its vocabulary ids before the prefetch dropped the blocks it had
already hinted, which on a warm server was all of them. The profile-only accounting also
added a check and an out-of-line call to every vocabulary block lookup. The serializer now
tests the hinted bit of each id's block first and returns without allocating when all are
set, and the profile hooks inline to a load and a branch. After these changes
`employee-docs` takes 1.2% more instructions than the base, `star-lookup` 1.0%,
`values-star` 1.3%, and the other measured queries less than 1.1%.

The timing screen on forge flagged the execution time of `count-all` and `distinct-obj`,
which run in about 3 microseconds. A build that counts instructions and cycles in the
timed window of both binaries showed the same work in that window (10,908 against 10,988
instructions for `count-all`, 9,256 against 9,275 for `distinct-obj`). With that counting
code added to both, the execution ratios became 1.04 and 0.94. A ratio of this size at 3
microseconds therefore follows code placement rather than added work, and the wall time
of both queries stays within 1.5% of the base.

### Corrected-source measurements

These measurements of 2026-10-23 compare the engine of main at `b7b6f760` (B) with the
same source without X07 (A). Later main commits up to `6699f27d` do not touch the read
path. X07 reached main through two merges. `d370602e` brought the isolated branch
`20f01c82..8ba362aa`, and `cd54765b` brought the five warm follow-ups. A reverts both
merges on top of `b7b6f760` and keeps the later work that edited nearby lines, such as the
`Col` column type and the `decode_ahead` and `grow_input` flags. Of the 5,407 code lines
that differ between A and B, 5,393 occur in the two X07 patches, and the other 14 are type
names, a later test fix inside `ioacct.rs`, an array length and formatting. A full revert
was used because the four flags and window 0 leave X07 paths active, and because a new
runtime switch would itself be new engine code.

**Warm instructions.** On atlas (Intel i5-13500, the CPU model of forge), each build
served its own 1.05M store with `sparkles --result-cache-mb 0 serve --timeout 600` pinned
to one core, and `perf stat -e instructions:u` counted the server over 2,000 requests
after 200 warm-ups. The rounds ran A, B, B, A, and two rounds of one build agreed within
0.05%. `scripts/x07-warm-insns.py` runs this protocol.

| Query | B against A | Query | B against A |
|---|---:|---|---:|
| `employee-docs` | 1.000 | `count-all` | 1.003 |
| `star-lookup` | 0.999 | `distinct-obj` | 1.005 |
| `values-star` | 1.001 | `types-grouped` | 1.002 |
| `path-plus` | 1.003 | `predicate-counts` | 0.999 |
| `subquery-agg` | 1.013 | `range-topk` | 1.048 |

The other 18 queries of the suite, at 200 or 20 requests, ran at 0.991 to 1.022 of A.
`employee-docs` is within the 2% gate, and every query is within 5%, with `range-topk`
closest to the limit. All answers were identical.

**Warm read hints.** A second server ran under `strace -e trace=madvise`, and each call
was attributed to a query by its time. B made no read hint in the warm pass of 23 of the
28 queries. `contains`, `lang-filter`, `regex-iri`, `order-by-full` and `export-500k`
issue `MADV_WILLNEED` on every warm pass in both builds, as many in B as in A or fewer.
They come from the vocabulary look-ahead of dense passes (`vocab::Ahead::at`), which
predates X07 and is deliberate prefetch. The gate measures the warm overhead that X07
adds, so it counts only hints that X07 adds, and it passes.

**Cold preparation.** Each cold sample evicts every file of the store from the page cache
with `posix_fadvise(POSIX_FADV_DONTNEED)` and starts a fresh server, which needs no root.
`fincore` showed no resident page of the store after an eviction. The filesystem was
trimmed with `fstrim` before the stores were loaded. On forge and atlas, sudo
authenticates through the forwarded SSH agent, so `fstrim` and `drop_caches` work only
from a session that forwards the agent, and fail from a detached job.

**Cold A/B on forge.** `bench-regressions.py --cold` took 7 samples per round, in rounds
A, B, B, A, and 8 more interleaved rounds for the six closest queries. No query of the
28 is more than 5% slower in B at either size. The largest ratio is `path-plus` at 1.041
at 10.5M, with overlapping ranges. X07 makes `star-lookup` 41% faster and
`employee-docs` 30% faster at 10.5M, and 14% and 25% faster at 1.05M.

| Cold, forge, median ms | 1.05M A | 1.05M B | 10.5M A | 10.5M B |
|---|---:|---:|---:|---:|
| `star-lookup` | 20.8 | 17.8 | 37.4 | 22.2 |
| `employee-docs` | 16.5 | 12.4 | 26.3 | 18.4 |
| `values-star` | 11.6 | 10.6 | 11.3 | 10.1 |
| `path-plus` | 7.9 | 8.0 | 6.3 | 6.6 |

**Targets.** `bench.sh --mode cold` (median of 3) measured B and Oxigraph 0.5.11 in the
same run on forge. Fluree was not re-measured.

| Query, cold | 1.05M B | 1.05M Oxigraph | 10.5M B | 10.5M Oxigraph |
|---|---:|---:|---:|---:|
| `star-lookup` | 13.2 | 14.9 | 18.8 | 15.4 |
| `values-star` | 9.2 | 6.3 | 8.9 | 5.7 |
| `employee-docs` | 12.0 | 15.3 | 15.1 | 14.1 |
| `path-plus` | 6.5 | 3.8 | 5.7 | 2.2 |

`star-lookup` at 1.05M meets its target, and `employee-docs` at 10.5M is within 1.1 times
the Oxigraph of the same run. `values-star` misses at both sizes (1.45 and 1.56 times
Oxigraph), `path-plus` misses at both (1.69 and 2.65 times), and `star-lookup` misses at
10.5M (1.22 times). `employee-docs` at 1.05M is faster than Oxigraph but its target came
from Fluree's earlier figure, which was not re-measured.

**A6.** Sixteen concurrent cold point lookups at 10.5M took a median of 13.1 ms alone and
10.9 ms next to a running `export-500k` in B, so the export did not slow them. No call
changed the mapping advice after the server was ready. `scripts/x07-concurrent-cold.py`
runs this check. A6 holds.

**Window sweep.** At 10.5M, 1, 4 and 16 MiB windows gave medians within the noise of each
other on eleven sparse and dense queries. For example `star-lookup` took 22.0, 21.0 and
22.6 ms and `export-500k` 128.4, 128.9 and 126.1 ms.

The 1.01B dense gate A5 and the 1.01B window sweep remain open, because no 1.01B store
was available on forge or atlas. The full counter-cost gate A2 is not isolated by this
pair, which measures all of X07 together.

### Remaining cold gaps

A cold sample starts a fresh server on an evicted store, and the measurements of
2026-10-23 found that it costs about as much as a fresh server on a store whose pages are
all resident. On forge at 10.5M, `star-lookup` took a median of 17.9 ms cold and 14.4 ms
fresh, and `path-plus` 5.3 ms and 4.9 ms. The page cache misses therefore explain little
of the gap to Oxigraph, and the cost is CPU time in a process that has not yet run a
query. `profile=io` on atlas splits a fresh request at 10.5M as follows.

| Query, fresh | Server total ms | Plan ms | Execution ms | Columns decoded | Decoded MiB | Decode CPU ms | Rows read |
|---|---:|---:|---:|---:|---:|---:|---:|
| `star-lookup` | 14.8 | 1.6 | 11.9 | 136 | 34 | 64.9 | 102 |
| `employee-docs` | 12.7 | 1.3 | 9.8 | 92 | 23 | 41.4 | 28 |
| `values-star` | 5.5 | 2.0 | 2.7 | 8 | 2 | 3.8 | 22 |
| `path-plus` | 2.9 | 0.3 | 2.3 | 4 | 1 | 2.1 | 0 |

The decode CPU time is summed over the decode pool, so it can exceed the execution time.
Each lookup decodes whole 32,768-row columns of 256 KiB, so `star-lookup` decodes 34 MiB to
read 102 rows. A `perf` profile of the decode threads on forge put about 37% of their time
in the kernel clearing fresh pages for the decoded columns, about 37% in the varint
decoder and about 12% in LZ4. Turning off transparent huge pages for mimalloc made no
clear difference.

Planning decoded blocks too. The planner took the row count of a predicate's pattern from
the two edge blocks of its range, and on a cold process those were decoded to plan the
query. Commit `69714b13` takes the count of a pattern with only its predicate bound from
the predicate statistics of the generation, adjusted by the uncompacted delta, and falls
back to the block count when the statistics do not describe the same base. A test shows
that planning such a pattern decodes no block. In four interleaved rounds of 5 samples
each on forge, with curl as the client, it moved the cold medians at 10.5M as follows.

| Cold, forge, 10.5M, median ms | Before | After |
|---|---:|---:|
| `star-lookup` | 20.3 | 17.9 |
| `employee-docs` | 16.0 | 14.1 |
| `values-star` | 9.1 | 8.2 |
| `path-plus` | 5.5 | 5.3 |

These figures use a different client from the `bench.sh` columns above and compare only
with each other. The warm protocol of `scripts/x07-warm-insns.py` on atlas, at 1.05M in
rounds before, after, after, before, put `employee-docs` at 0.990 of the instructions
before the change and every query of the suite between 0.975 and 1.024. Starting the decode pool before the server listens was tried as well, in
the same protocol against the build with the statistics change. It moved no query by more
than the spread of the rounds, and it was not kept.

The probes that estimate joins from a VALUES table still decode up to two blocks per group
at planning time when the cache does not hold them, which is most of the 2 ms that
`values-star` spends planning. That budget is a deliberate tradeoff of plan quality
against plan time, and it was left unchanged. The rest of a fresh request, about 2 ms
between the server's total and the client's time for `path-plus`, is spent outside query
execution, in the handoff of a query that the server does not yet know to be quick to a
blocking thread and in the transfer. Changing that policy belongs to the execution work of
roadmap item 7 and was not attempted here.

### Phase 3 decision

Phase 3 should start, as its own change. The rule of §10 was that it starts if decoding,
without page faults, and the index wait are together larger than the gap to the target.
For `star-lookup` at 10.5M the execution time is 11.9 ms, almost all of it decoding, and
the gap to the target was 1.5 ms before the statistics change. Without the 37% spent
clearing pages, decoding still accounts for several times the gap. The same holds for
`employee-docs`, which decodes 23 MiB to read 28 rows. Segments of 1,024 rows would decode
about one thirty-second of each block for these lookups, which shrinks the decoder time
and the page clearing together.

Segments do not close every gap. `path-plus` decodes 1 MiB in about 2 ms, and segments
could remove most of that, but its target of 2.1 ms is below the fixed cost of a first
request outside execution. `values-star` also needs cheaper planning probes. Phase 3 is
also an on-disk format change, so it needs a new index format version, a clean refusal by
older builds, fixtures for the stores written before it, and its own index-size, load-time
and warm-decode gates from §6.4. For those reasons it was not folded into this change.

### Phase 3 results

Phase 3 follows §6.5. Index generations are written in format 3, with each column split
into frames of 2,048 rows and a `.seg` directory per permutation. This build opens
format 2 and rewrites it at the next compaction, and a build that reads only format 2
refuses a format 3 store with an error that names both versions. The fixtures in
`testsuite/formats/` hold a store of each format, and the format tests open both in
place, compact them and query them.

The gates were measured on forge on 2026-10-23 under the bench lock and in interleaved
rounds, after evicting the store with `posix_fadvise(POSIX_FADV_DONTNEED)` before each
fresh server. The cold rows at 10.5M compare main at `72d85c7f` with the final build at
`e86a371a` over four rounds of 11 samples each, and those at 1.05M over two rounds. The
warm, size, load and export rows compare main at `63d8a36d` with the build at `8dd019da`,
and a later instruction check of the final build matched them.

| Gate | Result |
|---|---|
| Cold `star-lookup` | 15.4 to 14.9 ms at 1.05M and 20.4 to 12.7 ms at 10.5M. |
| Cold `employee-docs` | 13.2 to 11.7 ms at 1.05M and 16.8 to 12.2 ms at 10.5M. |
| Other cold queries | `values-star` and `path-plus` are 21% to 38% faster. `knows-reach` is within 1% at 10.5M. `star-join` is 7% faster at 1.05M and 6% to 8% slower at 10.5M. |
| Warm instructions | Every query is within 0.969 to 1.024 of main, and `employee-docs` is at 0.971 to 0.978. |
| Warm read hints | A warm pass makes no `madvise(MADV_WILLNEED)` call. |
| Full scans and export | `export-500k` is at 0.98 to 0.99 of main cold and 0.99 to 1.02 warm. `order-by-full` is within 4% warm. |
| Index size | The generation at 10.5M grows by 3.0%, from 300.6 MB to 309.7 MB, and the permutation files by 3.3%. |
| Load | The 10.5M load takes 3.7 seconds with a peak resident memory of about 2.05 GB in both builds. |

The first version read segments whenever a range spanned at most a quarter of a block,
and that made cold `knows-reach` 38% slower, because a traversal of most of the people
read each block by many separate segments with their own page faults. Three changes
brought it back to about 5%. A block is read whole once a quarter of its segments have
been read one by one or once the join prefetch sees its ranges span a quarter of it, the
frames of a missed segment are hinted for every needed column together, and a small
directory is read ahead at open. A limit of an eighth instead of a quarter made
`employee-docs` slower and was dropped. The first warm builds also cost `star-lookup`
up to twice its warm time, because each request cut segments out of columns the cache
already held whole. A reader now uses cached whole columns in place, cut segments are
cached, and the join prefetch skips its work when the first range is cached.

That left `knows-reach` 5% slower at 10.5M, from the first few segment reads of each
block before it turned dense. A property path walk now marks every block of its
predicate's rows dense once it has reached two nodes per block, which brought
`knows-reach` to 0.98 to 0.99 of main without slowing `path-plus`.

`star-join` at 10.5M is a known cost of 6% to 8%, measured in two runs of 12 interleaved
rounds. Its profile decodes 108 MiB where main decodes 92 MiB, because the index join
reads up to a quarter of a block's segments one by one, across several requests, before
the block turns dense. Two fixes were measured and dropped. Halving the dense limit in
the join prefetch brought `star-join` to 1.01 of main in two rounds but made
`employee-docs` 6% slower. Copying a block's cached segments into its whole columns, so
that only the missing frames are decoded, left `star-join` at 1.07 of main, so the cost
is not the decoding itself. With segment reads turned off the same format 3 store ran
`star-join` at 0.97 of main, so the cost lies in the reads by segment of this join. It
is a follow-up under roadmap item 4, which [Phase 4 and the join read](#phase-4-and-the-join-read)
resolves.

### Phase 4 and the join read

`sparkles serve --prewarm` records a prewarm list for each persistent dataset at shutdown
and every `--prewarm-interval` seconds, 300 by default. The list is `prewarm.json` version
1 in the database directory, registered as a derived file kind in `formats.rs`. It names
the generation, the decoded parts of the block cache as block, part and column mask per
permutation, and the page ranges of the generation's other files that `mincore(2)` finds
resident, up to 4 GiB. The permutation data files are left out, because the decoded
columns cover them. The next start with `--prewarm` becomes ready as before and then reads
the list on one background thread at a lower CPU priority. It decodes the listed parts
without counting them toward a block's limit of segments read one by one, and reads the
pages with `posix_fadvise(POSIX_FADV_WILLNEED)` at most 64 MiB ahead of the reads that
wait for them. It stops when the block cache is full, when a compaction replaces the
generation and when the server shuts down. The shutdown joins the worker before it
records the last list. A list for another generation is ignored, and a list of an unknown
version or one that names a file outside the generation is refused with a warning while
the dataset serves as usual.

The cold cost that format 3 added to `star-join` came from the join prefetch, which skips
a join of more than 16,384 ranges. The `star-join` probes have 29,717 keys per pattern
across 63 blocks, so no prefetch marked their blocks dense, and each block was read a
quarter by segments before it was read whole. An index join now walks its later ranges in
a block when its first range there reaches a segment the cache does not hold, and marks
the block dense when they span more than a quarter of its segments. The walk runs once
per block, checks the request every `PREFETCH_CHECK_STEPS` ranges, and also runs when a
range that starts in a held segment continues into cold ones.

The gates were measured on forge on 2026-11-01 under the heavy lock, in interleaved rounds
of A, B, B and A with `bench-regressions.py`, comparing main at `04d49b57` with the lane.
The final code is `cd46d9c3`, and the prewarm, 1.05M and Oxigraph rows come from
`38deb1e8`, which differs from it only in the inlining of the lookahead. The
[run record](../benchmarks/synthetic/runs/2026-11-01-cold-lookups-forge/validation.json)
holds every sample.

| Gate | Result |
|---|---|
| Cold `star-join` at 10.5M | 85.7 to 76.9 ms in the final code, and 83.8 to 78.3 ms in `38deb1e8`. The unsegmented build at `72d85c7f` takes 77.8 ms on its own store, and `38deb1e8` takes 1.010 of that in the same rounds. |
| Other cold queries at 10.5M | No other query of the suite is more than 2% slower than main in the final code. |
| Cold at 1.05M | A rerun of the queries that one pair flagged, in three pairs of 11 samples, put every one within 0.955 to 1.027 of main. |
| Warm at 10.5M | No query above 1 ms is more than 5% slower than main after a rerun of the flagged ones in four pairs. `star-lookup` runs 1.6% more instructions per request and `employee-docs` 2.5% more. |
| Prewarm | With the list of a warm pass, cold `star-lookup` goes from 11.4 to 3.3 ms at 10.5M, `employee-docs` from 10.5 to 3.2 ms, `values-star` from 7.3 to 3.7 ms and `star-join` from 77.9 to 33.4 ms. The background read takes 3 to 71 ms, and the time to ready stays at 52 ms. |

In `38deb1e8` the lookahead was inlined into the join's read loop, and `group-avg` and
`expr-agg-arg` at 10.5M ran 7.6% and 10.6% slower cold and 14% and 21% slower warm.
Neither reads through an index join. They ran 1.4% and 2.1% fewer instructions and 12% and
20% more cycles per request, with front-end counters that did not account for the
difference, so the change had moved how the compiler built code that these queries share
with the join. The final code keeps the first look at a block and the walk out of line,
marked `#[cold]` and `#[inline(never)]`. It runs both queries with the instructions and
cycles of main, at 1.001 and 1.004 of main warm and 0.995 and 0.969 cold, and keeps the
`star-join` gain. The cold check before each fresh block's read accounts for the extra
instructions of the warm point lookups, and roadmap item 516 moves it to the cache miss.

The cold rows of `bench.sh` against Oxigraph, in two rounds of five restarts per engine on
forge, give these medians and the §9 targets at 1.1 times Oxigraph's times of the same
run.

| Query, cold, ms | Oxigraph 1.05M | Sparkles 1.05M | Oxigraph 10.5M | Sparkles 10.5M | Targets |
|---|---:|---:|---:|---:|---|
| `star-lookup` | 21.2 | 12.4 | 19.0 | 10.0 | Met at both scales. |
| `values-star` | 7.3 | 6.7 | 7.2 | 5.9 | Met at both scales. |
| `employee-docs` | 19.2 | 9.2 | 16.0 | 10.1 | Met at both scales, and below Fluree's 10.2 ms at 1.05M from §9. |
| `path-plus` | 2.7 | 3.3 | 2.2 | 3.3 | Not met. |

### First request after a start

The remaining `path-plus` gap was not in the reads of the store. A probe that starts a
fresh server on an evicted store, polls `/$/ready` as `bench.sh` does and times the first
query with curl found the server's own total at about 2.4 ms on forge at 10.5M, of which
parsing, planning, execution and serialization took 0.8 ms. The process spent about
0.15 ms of user time on the request. The rest of the first request went to three costs
that any query pays once per process. The first was 100 to 150 page faults on the 100 MB
of machine code. The second was mimalloc clearing fresh pages on first touch. The third
was state that the query path builds on first use, such as the regular expression that
`select_star_columns` compiles and the CPU limits that `available_parallelism` reads from
the cgroup files. A second, unseen query text in the same process took a fraction of
that time.

The harness hides this cost from Oxigraph and not from Sparkles. `bench.sh` waits for
Oxigraph with the query `ASK{}`, so Oxigraph's query path has run once before the timed
request, while it waits for Sparkles on `/$/ready`, which runs no query. The harness is
unchanged, and the timed requests of both engines are the same queries as before.

`serve` now takes two steps before it reports ready, in `crates/sparkles-http/src/warm.rs`.

* It runs one query that reads no data, `SELECT (COUNT(*) AS ?c) WHERE { VALUES ?x { 1 } }`,
  through the query path of the HTTP API on a tokio worker, against a scratch in-memory
  dataset that is not registered. No request can reach that dataset, and the query is
  neither logged nor counted in the metrics. The served stores are not read, so their
  files stay as cold as before. `--no-warm-up` turns it off.
* A background thread maps the executable's code with `madvise(MADV_POPULATE_READ)` on
  the ranges that `/proc/self/maps` lists as executable for `/proc/self/exe`. It takes
  about 5 ms from the page cache and adds about 100 MB of shared file pages to the
  resident set, which the kernel can reclaim under memory pressure. An idle server with one
  empty dataset measured 122 MB resident with the mapping and 50 MB without it.
  `--no-code-prefault` turns it off, and it does nothing outside Linux 5.14 or later.
  This step now only reads the code into the page cache, as
  [X08](X08-disk-spill-and-server-memory.md#machine-code-in-the-resident-set) describes.
  In 28 paired first-request rounds on quiet `forge` Intel (`i5-13500`,
  `CARGO_PROFILE_RELEASE_DEBUG=0`, `e50990dc8` against `aa28c2301`), ready time fell from
  79 to 83 ms down to 69 to 71 ms. The first `values-star` rose from 4.772 to 5.100 ms
  (`+0.656 ms`, 95% CI `[+0.120, +0.978]`), while `path-plus` (`3.016` to `3.158 ms`,
  `+0.244 ms`, 95% CI `[-0.085, +0.447]`) and `count-all` (`2.470` to `2.580 ms`,
  `+0.056 ms`, 95% CI `[-0.054, +0.256]`) stayed within noise. Item 572 tracks recovery
  of `values-star` before `v1`.

Only `serve` takes either step, so the embedded library and the other commands are
unaffected. The time to ready stayed at about 75 ms in every variant below.

The variants were measured on forge with the probe, in interleaved rounds of 10 to 12
fresh servers per variant, and these are the medians of curl's total time for the first
`path-plus`. The base is `6d518b71`, and the other variants ran in an experiment build of
the same source whose environment switches turned each step on. The final code is compared
with main further below.

| First cold `path-plus`, forge, median ms | 10.5M | 1.05M |
|---|---:|---:|
| Base | 3.59 | 3.87 |
| Code mapped ahead | 2.52 | 3.34 |
| Warm-up query on the served dataset | 1.70 | 2.34 |
| Warm-up query on a scratch dataset | 1.55 | 2.28 |
| Both, with the scratch dataset | 1.60 | 2.25 |
| Both, with the served dataset | 1.51 | 2.04 |

The scratch dataset was kept over the served one, because a warm-up on the served store
would read its files and make every later measurement of a cold store less cold. The
mapping of the code is kept although `path-plus` gains little from it next to the warm-up,
because the larger first queries gain from it consistently.

| First cold query, forge, 10.5M, median ms | Base | Warm-up | Warm-up and code mapped |
|---|---:|---:|---:|
| `star-lookup` | 11.64 | 9.89 | 9.51 |
| `values-star` | 6.98 | 4.79 | 4.59 |
| `employee-docs` | 10.47 | 9.32 | 8.59 |
| `star-join` | 125.4 | 115.7 | 115.7 |

Two other ideas were measured and not kept, as
[PERFORMANCE-EXPERIMENTS.md](../PERFORMANCE-EXPERIMENTS.md#server-and-request-handling)
records. Leaving readiness probes out of the quiet time that decides whether a first run
stays on the receiving thread changed nothing measurable. Turning transparent huge pages
off for mimalloc helped a server without the warm-up but less than the warm-up did.

A first query that arrives about 2 s after the server became ready is slower again. With
10 fresh servers per variant at 10.5M, curl timed it at 11.6 ms on the base, where the
execution took 8.1 ms, and at 9.6 ms when a client sent a warm-up query before the wait,
where the execution took 0.03 ms and most of the time passed outside the server's timers.
That cost follows the wake-up of idle threads and cores rather than any work of the query,
and it is a follow-up under roadmap item 572.

A later run at 1.05M found a second part of that cost. After a pause of 0.2 s or more past
readiness, cold `count-all` spends about 8 ms in its one vocabulary read instead of 0.2 ms,
and single direct reads on forge's NVMe drive sometimes take about 8 ms after such a gap,
which is consistent with the drive waking from a low-power state. The
[synthetic results](../benchmarks/synthetic/RESULTS.md#cold-against-fluree-at-105m) hold
that run. In it Sparkles led Fluree on all eight cold queries sent right after readiness,
including `count-all` and `contains` of the §9 stretch target, and Fluree led `count-all`
after a 1 s pause. `star-join` and `lang-filter` were not measured.

The final code was compared with main at `21da069d` on forge on 2026-11-02, with both
binaries built the same way and both forge locks held for the whole run. The
[run record](../benchmarks/synthetic/runs/2026-11-02-first-request-forge/validation.json)
holds every sample. In interleaved cold rounds with `bench-regressions.py`, every one of
the 31 queries ran faster at both scales, with one answer hash per query. The geometric
mean of the ratios was 0.822 at 10.5M and 0.786 at 1.05M, and the slowest query was
`order-by-full` at 0.993 and 0.997. The small queries gain the most, because the first
request no longer pays for the process's first query.

| Cold, forge, median ms | 10.5M main | 10.5M new | 1.05M main | 1.05M new |
|---|---:|---:|---:|---:|
| `path-plus` | 4.07 | 2.28 | 4.41 | 2.37 |
| `star-lookup` | 11.70 | 9.24 | 13.28 | 11.50 |
| `values-star` | 7.30 | 4.70 | 7.55 | 5.93 |
| `employee-docs` | 10.52 | 8.67 | 9.76 | 8.43 |
| `count-all` | 3.57 | 1.71 | 3.33 | 1.69 |
| `star-join` | 80.03 | 78.58 | 22.05 | 20.07 |

Warm, `regex-iri` ran 8.1% and `lang-filter` 5.3% slower than main at 10.5M, consistently
in each of eight rounds, while the other flagged queries were within 1%. The new build
with `--no-warm-up --no-code-prefault` ran both as fast as with the steps on, so the cost
comes with the rebuilt binary rather than with either step, as with the code placement
that [Phase 4 and the join read](#phase-4-and-the-join-read) describes. The Namespace
screen measured both within 2% of main. Roadmap item 574 follows it up.

The cold rows of `bench.sh` against Oxigraph ran in two rounds of five restarts per engine
and query. These rows measure the server's first request after a start. The harness is
unchanged, so it still waits for Oxigraph with a query and for Sparkles without one, and
both engines answer the same timed queries as before.

| Query, cold, ms | Oxigraph 1.05M | Sparkles 1.05M | Oxigraph 10.5M | Sparkles 10.5M | Targets |
|---|---:|---:|---:|---:|---|
| `path-plus` | 2.54 | 2.49 | 2.25 | 1.80 | Met at both scales. |
| `star-lookup` | 20.26 | 10.69 | 20.02 | 9.15 | Met at both scales. |
| `values-star` | 7.52 | 4.68 | 6.94 | 3.95 | Met at both scales. |
| `employee-docs` | 19.16 | 7.99 | 18.37 | 8.73 | Met at both scales. |

Main took 4.15 and 3.52 ms on `path-plus` in the same rounds. The four targets of §9 are
met, at 1.1 times Oxigraph's times of the same run.

### Dense reads at 1.01B

Gate A5 and the window sweep ran on forge on a format 3 store of 1,014,683,275 quads, which
`6d518b71` loaded in 485 s with a peak resident memory of 7.7 GB. The 30 GB store was read
cold, evicted with `posix_fadvise(POSIX_FADV_DONTNEED)` before each fresh server, in two
interleaved passes of 7 samples per variant with `bench-regressions.py --cold`. Every
variant returned one answer hash per query. The default window is 4 MiB, and "off" sets
`SPARKLES_IO_HINTS=off`, while "both off" also sets `SPARKLES_SPARSE_VOCAB=off`.

| Cold, forge, 1.01B, median ms | Default | Hints off | Both off | 1 MiB window | 16 MiB window |
|---|---:|---:|---:|---:|---:|
| `export-1m` | 1,293 | 22,118 | 22,108 | 1,292 | 1,296 |
| `entity-facts-1` | 8.7 | 59.7 | 84.1 | 8.7 | 8.7 |
| `entity-facts-2` | 10.3 | 84.1 | 100.7 | 9.7 | 9.2 |
| `entity-summary-1` | 7.3 | 18.9 | 67.9 | 6.8 | 6.9 |
| `label-regex` | 39.4 | 85.8 | 137.1 | 50.3 | 41.5 |
| `abstract-contains` | 523 | 833 | 846 | 529 | 524 |

A5 holds. With hints on, `export-1m` takes 1,293 ms, far below the 22,118 ms of the same
build with hints off, and `entity-facts-1` takes 8.7 ms against its gate of 15.2 ms.
`label-regex` takes 39.4 ms against its gate of 68.5 ms. `export-1m` is 4% above the 1,239
ms of §9, which was measured on a format 2 store with an earlier build, and no format 2
store of this size was available to repeat that measurement. The hints-off export of a
format 3 store is now 17 times slower than with hints, where on format 2 it took 1,231 to
1,239 ms and was faster than the 1,883 to 1,956 ms with hints. Both are follow-ups under
roadmap item 573. The windows of 1, 4 and 16 MiB are within the noise of each other
on every query except `label-regex`, where the 1 MiB window is 28% slower than the
default, so the default of 4 MiB stays.

### Plan-time lookup and constant columns

The recorded I/O profile of cold `count-all` at 1.05M shows no index read. Its count comes
from the generation's metadata in about 0.01 ms, and 8.4 ms of the 8.8 ms that the server
spent after a 1 s pause went to one vocabulary lookup. The planner resolved `rdf:type` for
every basic graph pattern to register star items, although only a pattern with a constant
predicate makes one. It now resolves the term only for a group that has such a pattern. The
grouped counts of the statistics look it up only for a scan of the shape that counts
classes. This keeps the rule against reads before readiness, since nothing moves to open.

`outlink-classes-2` probes `rdf:type` at scattered subjects rather than scanning a posting
list, so a longer sequential read-ahead would read blocks it does not use. Each probed
segment instead asked for three frames, those of the predicate, subject and object, that
lie apart in the file. In `pso` and `pos` nearly every block holds one predicate. The keys
are sorted, so a block's first and last keys prove a column constant when they agree on it
and on every column before it. The block cache now makes such a column from the key instead
of decoding its frame, and point and segment reads ask the kernel only for the other
frames. The read-ahead of a longer pass still joins requests that lie at most 64 KiB apart,
so it can read a constant frame that falls in such a gap. All blocks and segments with the
same value and length share one entry in a namespace. Blocks below half the full size, and
logical index views, keep their own columns.

A damaged predicate frame in such a block no longer fails a query. A full `sparkles check`
still reads and verifies every frame. Compaction verifies the data it rewrites, but partial
compaction of a Format 6 generation reuses the ranges that no edit touches without reading
their frames, so it is no substitute for the check.

Neither change has been timed on Forge. Readers of one predicate now meet on the reference count and
the cache shard of one column, which may cost warm throughput with many clients. Item 1779
holds the measurements on Forge, and item 40 the memory.

### Partitioned stores and the statistics check

Two costs of a cold query were found with `profile=io` on atlas, on a synthetic store of
41,537,515 quads whose default `partitioned` layout has five ranges per quad order. The
queries have the shape of `outlink-classes-2`, with 60, 150, 300 and 600 outlinks.

The read hints did nothing on a partitioned store. Every hint looked for the one data file
of a `flat` permutation or vocabulary, which a partitioned one does not have, so each cold
probe and term waited for its own page fault. The hints now resolve the range or vocabulary
partition that holds the block. The read-ahead of a pass counts offsets over the files laid
end to end, so its window and its bridged gaps of at most 64 KiB keep their bounds, and no
request crosses a file. A hint takes a mapping that a reader holds or maps the generation's
own file, under the lock that a transfer to the cold tier takes to remove that file. It
never waits for a lock, downloads a range or verifies a copied file. When a transfer or
another mapping holds a lock, the hint is skipped and the reader maps the file. Scattered
hints of a sorted pass over a vocabulary list their blocks on the stack in batches of 512,
since the key buffer of the pass can use up the caller's memory charge.

When a generation holds one graph, the block cache fills the graph column instead of reading
it, so a probe reads one frame less. The quads per graph of the statistics must name one graph
with every quad, and the first and last keys of `gspo` must agree with it, since opening a
`flat` store does not verify its fences. A damaged graph frame in such a store fails `sparkles
check` and no longer fails a query.

The first query that planned a join also read and hashed the whole of `stats.bin`, 13 MB in
this store, since Reader 17 moved the characteristic sets out of `stats.json`. That took
about 16 of the 20 ms of planning, of which the hash alone is 7 ms. `serve` now runs this
check on a background thread once it is ready, and a compaction checks the file it
publishes before the switch. Nothing is read before readiness, so a server that a failed
dataset keeps from being ready leaves the check to the first query that needs it. A query
that arrives during the check waits for it, as it did before, so a join sent right at
readiness still pays for most of it. A drain ends the check within 256 KiB of hashing or of
scanned records, or within about 10 ms while a query runs the check, and the shutdown waits
for the thread. The cost is the file's pages in the resident set, which the kernel can
reclaim, and each family keeps at most 32,768 sets. The embedded library still checks on
first use.

The base is `e50990dc8`. The new build started the check before readiness, so its rows at
readiness are not measurements of the current code, which starts it after. Both slim
release builds ran in interleaved rounds of fresh servers on evicted files, with equal
answers. Other builds ran on the host, with a load average of 4.5 to 6, so the ranges are
wide.

| Cold, atlas, median ms (min to max) | Base | New |
|---|---:|---:|
| 60 outlinks, at readiness | 29.2 (27.3 to 51.6) | 20.3 (6.8 to 38.2) |
| 150 outlinks, at readiness | 35.3 (33.3 to 53.3) | 26.8 (18.6 to 48.0) |
| 300 outlinks, at readiness | 61.3 (40.9 to 84.9) | 31.1 (20.2 to 70.7) |
| 600 outlinks, at readiness | 68.7 (56.3 to 81.7) | 43.3 (32.2 to 59.8) |
| 60 outlinks, after 1 s | 32.8 (27.5 to 130.6) | 16.7 (6.9 to 46.1) |
| 150 outlinks, after 1 s | 45.9 (33.8 to 239.9) | 20.1 (10.2 to 72.0) |
| 300 outlinks, after 1 s | 79.9 (45.4 to 136.0) | 41.7 (14.3 to 90.2) |
| 600 outlinks, after 1 s | 81.3 (60.0 to 149.9) | 55.9 (24.5 to 88.7) |
| `count-all` at 1.05M, at readiness | 0.98 (0.51 to 4.49) | 0.68 (0.51 to 11.27) |
| `count-all` at 1.05M, after 1 s | 1.06 (0.89 to 1.99) | 1.12 (0.90 to 49.77) |

Major page faults per cold query fell from between 250 and 2,003 to at most 7. `count-all`
reads no file in either build, since the change under
[Plan-time lookup and constant columns](#plan-time-lookup-and-constant-columns) already
removed its one read, and its two builds do not differ beyond the noise.

Warm, the median request took 1.9% to 3.1% longer than the base for 60 to 600 outlinks,
and 16 clients had 0.4% to 2.7% less throughput. With the hints off in both builds the
requests still took 1.0% to 2.4% longer, and the base against itself differed by up to
2.1%, so this host cannot tell a small warm cost from noise. Item 1779 settles it.

The 1.24B DBpedia store did not fit on that host. The published 43.8 ms predates
both `stats.bin` and the partitioned default, so it held neither cost.

Numeric read hints now reach each vocabulary partition that holds a requested number.
Sparkles requests the mapped pages for kinds and ranks across all partitions before
locating the values and requesting their pages. The planner uses fixed-size batches
on the stack to prefetch sampled values.

### Cold reads on the reference Intel host

Six alternating pairs on the Core i5-13500 met both targets of item 1776.
One second after readiness, `cd7a5d64d1` took a median of 25.348 ms for
[`outlink-classes-2` on partitioned DBpedia](../benchmarks/dbpedia/RESULTS.md#cold-reads-on-a-partitioned-store)
against a 34.9 ms target and 1.0245 ms for
[`count-all` at 1.05M triples](../benchmarks/synthetic/RESULTS.md#cold-count-on-a-shared-store)
against a 2.8 ms target. The corresponding medians on `v0.1.0` were 24.178
and 1.258 ms. Both builds returned the same answers.

At readiness, the median for `geo-box` fell from 182.666 to 132.868 ms.
All six pairs favoured the new build and every request found 4,009 matches.
This comparison spans all changes between the revisions.

### Not done

Item 1779 still covers the peer comparisons, warm requests and concurrent throughput.
The first query after an idle start, dense exports at 1.01B and the warm cost of the
build that added the warm-up are roadmap items 572 to 574. The full
counter-cost gate A2 is not isolated. The rest of the follow-ups from the earlier phases
remain. These are
cheaper join probes at planning time on a cold process, a per-query set of hinted blocks in
the context to avoid a second hint of a block, I/O priority for read-ahead, and a `FILTER`
constant collector beyond the common comparison nodes. `bench-regressions.py` has `--io`,
which keeps each sample's server times and I/O profile, and `--prewarm`. The Namespace
screen still reports no I/O counters, and its primary metric excludes the plan time and
serialization time in which the prefetch work runs. The profile reads
`getrusage(RUSAGE_SELF)` for process-wide faults, and a per-operator `RUSAGE_THREAD`
breakdown is not built. `/$/stats` has no I/O counters, which are available only through
`profile=io` and `/$/metrics`. The prewarm reads only the files of the generation and the
block cache, so the result cache starts empty after a restart.
