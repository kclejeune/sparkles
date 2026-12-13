---
description: Published memory and disk measurements for Sparkles across index, cache and execution settings.
---

# Memory and disk results

This is a [manual report](../README.md#evidence-and-generated-reports). Read the
[reference setup and answer rules](../reference/README.md) with each result.

## Memory and disk

Sparkles uses more memory than QLever in exchange for speed, and less than Jena and
Oxigraph. The decoded-block cache, eager execution and mimalloc each trade memory for
speed, and each tradeoff is stated with its cost below.

### Server memory and index size

These are server resident sets (VmRSS, and VmHWM for peaks) and index sizes on disk from
the synthetic suite. Lower is better.

| 1.05M triples | sparkles | jena-fuseki | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| RSS 2 s after start (MiB) | 66 | 251 | 38 | 48 | **23** |
| RSS after every query ran once (MiB) | 189 | 1092 | 172 | 2291 | **75** |
| RSS after the run (MiB) | 408 | 1882 | **310** | 3077 | 1231 |
| Peak RSS during throughput (MiB) | 567 | 1889 | **339** | 3077 | 1241 |
| Index size on disk | 28 MiB | 132 MiB | **26 MiB** | 37 MiB | 147 MiB |

| 10.5M triples | sparkles | jena-fuseki | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| RSS 2 s after start (MiB) | 67 | 256 | 47 | 257 | **27** |
| RSS after every query ran once (MiB) | 668 | 3510 | 528 | — | **408** |
| RSS after the run (MiB) | **780** | 4923 | 795 | 2357 | 2074 |
| Peak RSS during throughput (MiB) | 1339 | 4930 | **939** | 2445 | 2074 |
| Index size on disk | 287 MiB | 1.3 GiB | **276 MiB** | 398 MiB | 1.4 GiB |

*Measured on Forge; commit revisions and run dates appear in [Run environment](#run-environment).*

Fluree has no reading after the 10.5M answer check, because its server had been killed at
the memory limit. Of Sparkles' 408 and 780 MiB after the run, 63 and 379 MiB are the block
cache. Readings after the run vary between sessions, and four interleaved runs of two
builds in one session gave 402 to 432 MiB after the run and 545 to 582 MiB at the peak at
1.05M. At 10.5M the largest per-query rises in peak RSS are `order-by-full` at 241 MiB,
`two-hop-count` at 202 MiB, `star-join` at 175 MiB and `knows-reach` at 94 MiB, which
include cache growth as well as intermediate results.

| DBpedia, 1.24B lines | sparkles | qlever | fluree |
|---|---:|---:|---:|
| Server RSS after the run (MiB) | 4,480 | **1,426** | killed at 14 GiB |
| Index size on disk | **28.7 GiB** | 33.4 GiB | 69.7 GiB |

The DBpedia RSS figures do not measure the same memory. Sparkles maps its index, so the
clean file pages it touches count toward its RSS and the kernel can reclaim them. QLever
reads with `pread`, so the file cache does not count toward its RSS. The numeric column
adds 20.7 MB on disk and 4.3 MB of resident memory to the Sparkles index.

<a id="memory-and-the-speed-it-buys"></a>

### Memory and the speed it buys

**The decoded-block cache** keeps decompressed index blocks, up to 1 GiB per dataset by
default (`--cache-mb`). These runs measured the 10.5M suite with four cache sizes. The
first three memory columns come from a fresh-server probe that runs all 28 queries once
and then three rounds of 160 concurrent star joins.

| Block cache | Probe RSS after the queries | Probe peak RSS | Suite RSS after the run | Held by the cache | Throughput (q/s) | Sum of 28 query means |
|---|---:|---:|---:|---:|---:|---:|
| 0 MiB | 150 MiB | 614 MiB | 304 MiB | 0 MiB | 127 | 3,548 ms |
| 256 MiB | 577 MiB | 985 MiB | 713 MiB | 255 MiB | 237 | 1,056 ms |
| 1024 MiB (default) | 724 MiB | 1101 MiB | 851 MiB | 378 MiB | 234 | 1,058 ms |
| 4096 MiB | 724 MiB | 1121 MiB | 849 MiB | 378 MiB | 231 | 1,056 ms |

Turning the cache off saves 547 MiB of RSS after the run, below QLever's 653 MiB, and
costs about 46% of throughput and a 3.4× slower suite. A 256 MiB cache saves 138 MiB at
the same speed on this workload, which touches about 378 MiB of blocks. A larger cache
adds nothing here.

**The `small` memory profile** sets a 256 MiB block cache and smaller result, SERVICE and
history caches and query budgets. A prefetch request may decode up to a quarter of its
block cache in parallel, with a floor of 64 MiB. On forge, with the result cache off, the
profile's geometric means are within 1% of the default profile's warm and cold at 1.05M and
10.5M and on the DBpedia 50M slice, and its cold `star-lookup` takes 18.5 ms against
18.1 ms. After every 10.5M query ran three times the server held 709 to 720 MiB of RSS
against 775 to 794 MiB with the default profile.
[X08's Outcome](../../specs/X08-disk-spill-and-server-memory.md#small-profile-retune-and-the-phase-1a-control-item-97-2026-10-23)
has the runs.

**The result cache** answers repeated queries from memory, up to 512 MiB per dataset
(`--result-cache-mb`). It was off in every run on this page.

<a id="streaming-execution"></a>

**Automatic execution** is the default over HTTP, in the CLI, in Node and in the JVM
library. Eager execution materializes each operator's result within the query's row and
memory budgets, and streaming execution returns bounded batches and charges growing
operator state to the budget, while sorts and some operators still need their full input.
Automatic execution streams plain scans from an estimated thousand rows, groupings and
the FILTER EXISTS and NOT EXISTS that a key set answers from an estimated 20,000 input rows,
and a plan whose eager output would outgrow the memory the query may use while the
cursor's own state fits. It runs every other plan eagerly, because eager is faster on
several shapes at 12 threads.

Each case below is one request to a fresh server process at 10.5M, which reports the
query's allocation estimate in the native metadata and its peak RSS in `VmHWM`.

| 10.5M, one request | Eager | Automatic |
|---|---:|---:|
| Full scan, first 10 rows, allocation estimate | 241.0 MiB | **1.0 to 1.1 MiB** |
| Full scan, first 10 rows, server peak RSS | 804 MiB | **63 to 66 MiB** |
| Full scan, first 10 rows, wall time | 240 to 320 ms | **2 to 5 ms** |
| Full scan, 10.5M rows as TSV, server peak RSS | 881 to 889 MiB | **580 to 582 MiB** |
| Full scan, 10.5M rows as TSV, wall time | 5.20 to 5.69 s | 4.87 to 5.46 s |
| Name scan, 1.02M rows, allocation estimate | 16.3 MB | **5.0 MB** |
| Name scan, 1.02M rows, server peak RSS | 140 MiB | **121 MiB** |

*Measured on forge.*

A streamed answer stopped after `send` rows reports an unknown total, where the eager
answer counted all 10.5M rows. The automatic decision costs a small query nothing that
`perf stat` can see, with user-space instructions per request within −0.2% to +0.1% of an
eager-only build over 1,000 requests each of `star-lookup`, `values-star`, `employee-docs`
and `star-join` at 1.05M.

A probe binary that interleaves the modes in one process measured streaming time divided
by eager time at 10.5M, where under 1 means streaming is faster
([X05](../../specs/X05-streaming-query-execution.md#streaming-parity-2026-10-17)).

| 10.5M, ratio of streaming to eager | 12 threads | 1 thread |
|---|---:|---:|
| TSV, 500,000 rows | **0.86** | **0.83** |
| TSV, name scan of 1.02M rows | **0.89** | **0.91** |
| Range top-k, rows only | 1.56 | **0.94** |
| Expression ordering, rows only | 1.08 | **0.89** |
| Substring filter, rows only | 1.45 | 1.02 |
| Regular expression filter, rows only | 1.50 | 1.07 |

*Measured on Forge (see [Run environment](#run-environment)).*

Small scans stream faster too, which is why automatic execution streams scans from an
estimated thousand rows. The scans read `foaf:name` with `LIMIT` and `ex:city`, which has
20,000 triples. The first table measures the probe binary in one process, and the second
measures automatic execution over HTTP, each line the median of three rounds of the median
wall time of 60 TSV requests from curl to a fresh server at 10.5M with one Rayon thread, the
server and client pinned to their own cores. A first run sets `SPARKLES_NO_IN_PLACE`, so
that every request is planned and runs as a first one does. A repeat lets a query that
answered in under 10 ms run eagerly in place, which a streamed answer also earns. The wall
times include a constant floor of about 1.97 ms in the client path, which hides
differences at 1,000 and 5,000 rows.

| 10.5M, TSV, ms | Eager, 12 threads | Streaming, 12 threads | Eager, 1 thread | Streaming, 1 thread |
|---|---:|---:|---:|---:|
| 1,000 triples | 0.332 | **0.259** | 0.335 | **0.260** |
| 5,000 triples | 1.604 | **1.126** | 1.610 | **1.229** |
| 50,000 triples | 15.590 | **8.057** | 15.676 | **12.034** |
| 100,000 names | 19.151 | **16.888** | 30.216 | **23.228** |

| 10.5M, TSV over HTTP, ms | First run | Repeated |
|---|---:|---:|
| 1,000 rows | 2.014 | 2.013 |
| 5,000 rows | 3.149 | 3.155 |
| 20,000 rows | 5.461 | 6.443 |
| 50,000 rows | 14.007 | 14.004 |

*Measured on forge.*

<a id="batch-kernels-and-disk-spill"></a>

#### Batch kernels and disk spill

The cursor's merge and hash joins, counts, groupings and
DISTINCT run on column kernels, and sorts, groupings, unordered DISTINCT, hash joins,
merge-join runs and a DISTINCT below its ORDER BY can spill (X08 Phase 2). `serve`
spills by default. A probe binary interleaved eager and cursor runs of each query in one process,
reading every row. The table gives the cursor's time divided by the eager time, the median
of three to five rounds, where under 1 means streaming is faster.

| Ratio of streaming to eager | 1.05M, 1 thread | 10.5M, 1 thread | 10.5M, 8 threads |
|---|---:|---:|---:|
| `expr-agg-arg`, a grouped SUM of an expression | **0.50** | **0.51** | **0.51** |
| `group-avg`, grouped AVG and COUNT then top 10 | **0.90** | **0.61** | **0.71** |
| `expr-bind-group`, a COUNT by a computed key | **0.70** | **0.66** | **0.78** |
| `x-group-out`, 2,000 groups of a join | **0.91** | **0.83** | **0.75** |
| `x-group-knows`, a COUNT per subject | **0.65** | **0.70** | **0.79** |
| `optional-count`, COUNT over OPTIONAL | **0.88** | **0.80** | **0.79** |
| `minus`, COUNT over MINUS | **0.88** | **0.82** | **0.83** |
| `x-distinct-out`, DISTINCT of a scan | **0.90** | **0.93** | **0.96** |
| `distinct-join`, DISTINCT of a join | 1.09 | **0.95** | **0.99** |
| `optional-chain`, two OPTIONAL joins | 1.00 | 1.33 | **0.92** |
| `x-hash-join`, a hash join's 1.75M rows | 1.10 | 1.02 | **0.99** |
| `x-join-out`, an index join's 1M rows | 1.28 | 1.03 | **0.98** |
| `star-join` | 1.03 | 1.09 | 1.16 |
| `regex-iri` | 1.26 | 1.26 | 1.30 |
| `order-by-full`, a sort of 1.02M rows | 1.01 | **0.69** | **0.82** |

*Measured on a Namespace instance (see [Run environment](#run-environment)).*

Every grouped query streamed faster at every size and thread count, so automatic
execution streams groupings from an estimated 20,000 input rows, counts over OPTIONAL
and MINUS included. Joins without a grouping stay eager, because they measured slower or
mixed. The cursor also holds much less. At 10.5M its ledger peaked at 2.2 MB for
`optional-count` against 19.8 MB eagerly, and 2.6 MB for `distinct-join` against
102.1 MB. A full sort stays eager by default, because the in-memory cursor sort holds its
whole input with decoded keys, 580 MB in the ledger against 31 MB eagerly.

<a id="charged-distinct-buffers"></a>

#### DISTINCT on charged buffers

DISTINCT keeps its set in `Charged` buffers, which take their charge from their own
allocations ([X19](../../specs/X19-charged-buffers/SPEC.md#distinct)). This comparison
ran the build before that change as A against the charged-buffer build as B on `forge`, at
1.05M quads with one Rayon thread and no budget that binds. Each mode ran 8 rounds of
A, B, B, A with a fresh pinned server per process and 20 timed requests per query, both
passes were valid with a same-binary spread of 1.9% and 2.8%, and both builds returned
the same answers. The table gives median server execution times and the ratio of B to
A. A bold ratio was above 1 in every round, or below 1 in every round for a gain.

| 1.05M, ms | Streamed, A | Streamed, B | Ratio | Automatic, A | Automatic, B | Ratio |
|---|---:|---:|---:|---:|---:|---:|
| `distinct-one`, DISTINCT of one column | 2.92 | 2.85 | **0.975** | 2.98 | 2.98 | 1.000 |
| `distinct-two`, DISTINCT of two columns of a join | 6.54 | 6.59 | **1.008** | 7.66 | 7.69 | 1.004 |
| `distinct-two-wide`, DISTINCT of two columns of a two-hop join | 32.3 | 33.4 | **1.033** | 41.6 | 41.7 | 1.001 |
| `distinct-join`, DISTINCT of one column of a join | 3.79 | 3.80 | 1.002 | 3.63 | 3.63 | 1.000 |
| `class-predicate-list`, DISTINCT predicates of a class | 0.935 | 0.903 | **0.965** | 0.938 | 0.906 | **0.965** |
| `class-predicates`, COUNT(DISTINCT) per predicate of a class | 0.944 | 0.915 | **0.970** | 0.946 | 0.914 | **0.966** |

*Measured on forge.*

Streamed `distinct-two` takes 51 µs longer and streamed `distinct-two-wide` 1.07 ms
longer, and [roadmap item 1237](../../ROADMAP-DETAILS.md#performance-follow-ups) holds both costs with their recovery.
In the streamed `distinct-two-wide` pass the processes of B took 32.2 to 33.8 ms by
median and those of A 31.0 to 33.6 ms, with no trend across the run. The same query
under automatic execution shows no difference. `distinct-obj` and `predicate-subjects`
take 4 to 9 µs, below what this harness resolves, and showed no slowdown. See
[Run environment](#run-environment) for the revisions and sample record.

<a id="automatic-exists"></a>

#### Groupings with EXISTS

The cursor answers a FILTER EXISTS or NOT EXISTS from a key set
of its pattern. This comparison of eager and automatic execution ran with one Rayon thread,
four A, B, B, A rounds and fresh servers per round, and both modes returned the same
answers. The table gives the median server execution time of automatic execution divided
by that of eager execution.

| Ratio of automatic to eager | 1.05M | 10.5M |
|---|---:|---:|
| `not-exists-knows`, COUNT of `knows` edges without a reverse edge | **0.91** | **0.68** |
| `not-exists`, the bench query | 0.96, eager at this size | **0.96** |
| `exists-join`, the bench query | 1.01, eager at this size | **0.98** |
| `exists-group`, a grouped COUNT over FILTER EXISTS, top 10 | 1.01 | 0.99 |

*Measured on a Namespace instance (see [Run environment](#run-environment)).*

At 1.05M `not-exists` and `exists-join` filter fewer than 20,000 estimated rows and stay
eager, so their ratios compare a mode with itself.

Both executors also answer an EXISTS that is a BIND expression or an OPTIONAL condition
from the key set of its pattern, and automatic execution streams the BIND. The next table
gives median server times at 10.5M with one Rayon thread and three A, B, B, A rounds. The
first two columns are automatic execution before and after that change, and the last two
are eager and streamed execution of the after build. All runs returned the same answers.

| 10.5M, ms | Automatic, before | Automatic, after | Eager | Streamed |
|---|---:|---:|---:|---:|
| `exists-bind`, researchers grouped by BIND(EXISTS { ?p ex:authorOf ?d }) | 860 | **8.4** | 8.8 | **7.7** |
| `exists-bind-join`, students grouped by BIND(NOT EXISTS) on the city of their advisor's employer | 2,003 | **7.4** | 7.9 | **7.3** |
| `exists-optional`, students with an OPTIONAL advisor who wrote a paper | 1,079 | **12.9** | **12.5** | 57.4 |
| `optional-filter`, the same OPTIONAL with a plain FILTER condition | 41.3 | 40.8 | **12.3** | 45.9 |
| `exists-if`, an EXISTS inside IF, evaluated per key | 4,354 | 4,364 | **4,245** | 4,982 |

*Measured on Namespace instances (see [Run environment](#run-environment)).*

The cursor's conditional OPTIONAL hashed when these were measured. It now merges, and
the table of conditional OPTIONALs below measures it.

Both executors also answer an EXISTS inside a larger expression, such as IF, OR, an
aggregate argument or an ORDER BY key, from the key set of its pattern, and automatic
execution streams such plans. The next table compares the baseline build as A with the
nested-EXISTS build as B on `atlas` at 10.5M quads with one Rayon thread, three A, B, B, A
rounds and seven timed requests in each mode. It gives median server execution times, and
both builds returned the same answers in both modes.

| 10.5M, ms | Eager, A | Eager, B | Streamed, A | Streamed, B |
|---|---:|---:|---:|---:|
| `exists-agg`, SUM(IF(EXISTS { ?p ex:authorOf ?d }, 1, 0)) over researchers | 885 | **16.0** | 913 | **14.7** |
| `not-exists`, the bench query | 17.0 | 17.1 | 17.5 | 17.2 |
| `exists-bind`, as in the table above | 14.5 | 12.5 | 15.1 | **12.2** |
| `exists-bind-join`, as in the table above | 16.0 | 10.7 | 14.9 | **10.4** |
| `exists-union`, a COUNT over FILTER EXISTS of a UNION, which has no key set | 2,134 | 2,125 | 2,173 | 2,174 |
| `exists-union-bind`, a grouping by BIND(EXISTS) of a UNION | 1,549 | 1,538 | 1,521 | 1,545 |

*Measured on `atlas` (see [Run environment](#run-environment)).*

The medians of the short queries spread from 10 to 18 ms between rounds, so their
differences between builds are within noise. The UNION shapes are evaluated once per
distinct outer key, and B streams them in 1.00 and 1.015 times their eager time. A
sequential run of both builds on the laptop at the same size, which other builds kept
busy, gave `exists-if` 5,025 ms eagerly and 4,243 ms streamed before against 230 and
84 ms after, `exists-or` 1,010 and 916 ms against 72 and 24 ms, and `exists-order`
1,324 and 1,268 ms against 152 and 156 ms. An IF branch that is rarely taken,
`exists-rare`, went from 69 to 76 ms eagerly and from 12 to 26 ms streamed, because
every row is probed and the key set is built whether or not the expression reaches the
EXISTS. Item 1080 covers that cost.

The cursor merges an OPTIONAL with a condition over two inputs sorted on their shared
variable and tests the condition on each batch's pairs. The next table compares the
hashing baseline as A with the conditional-merge build as B on `atlas` at 10.5M quads with
one Rayon thread, three A, B, B, A rounds and seven timed requests in each mode. It gives
median server execution times, and both builds returned the same answers in both modes.

| 10.5M, ms | Eager, A | Eager, B | Streamed, A | Streamed, B |
|---|---:|---:|---:|---:|
| `optional-filter`, students with an OPTIONAL advisor that is not `ex:nobody`, counted | 27.9 | 27.2 | 46.6 | **19.3** |
| `optional-cond`, the advisors of students other than `ex:x`, listed | 20.5 | **18.6** | 70.1 | 19.4 |
| `exists-optional`, students with an OPTIONAL advisor who wrote a paper, counted | **19.4** | 21.7 | 49.1 | 19.7 |
| `knows-fail`, an OPTIONAL `foaf:knows` whose FILTER fails every pair | **148** | 150 | 304 | 198 |
| `knows-exists`, the same OPTIONAL with FILTER EXISTS on the friend | **132** | 133 | 319 | 181 |
| `knows-mixed`, the same OPTIONAL with a FILTER that ORs a comparison and a NOT EXISTS | 549 | **547** | 829 | 647 |
| `class-fail`, a conditional OPTIONAL that hashes in both modes | 82.4 | 83.0 | 78.1 | **77.7** |
| `class-exists`, the same with FILTER EXISTS | 36.2 | 38.5 | 36.7 | **32.5** |

*Measured on `atlas` (see [Run environment](#run-environment)).*

Where a left row had about one pair, B streamed in 0.71 to 1.04 times its eager time. A
person knew about 2.5 others, and over those pairs B streamed in 1.18 to 1.36 times its
eager time. Eager execution tested the condition over all of the matched pairs at once,
while the cursor emitted every pair and a candidate extension for each left row and then
tested the batch. Automatic execution therefore kept an OPTIONAL whose condition held an
EXISTS eager until item 570 qualified pair-condition testing below. The eager
differences between the builds were within the spread of their server processes, from
18.9 to 24.0 ms for `exists-optional` and from 31.5 to 45.2 ms for `class-exists`,
except eager `optional-cond`, which was faster on B in every round. With
`merge_left_join` off both builds hashed. Over two rounds, resampling the medians of
their server processes gave a 95% interval that reached 1.0 on every query except
streamed `knows-fail`, 305.3 ms on B against 302.5 ms on A, which item 1143 holds.

With `merge_pair_conditions` on by default, an eligible single-key conditional merge
OPTIONAL in the cursor tests its condition on the pairs decided by the loaded right batch
before copying output rows. A quiet comparison on `atlas` measured forced streaming at
10.5M quads with one Rayon thread, `--result-cache-mb 0`, six A, B, B, A rounds and twelve
timed requests per query per process, comparing the preceding baseline against the
integrated pair-condition candidate, comparing the candidate with `merge_pair_conditions`
off against on, and checking the baseline against itself. All five queries agreed across
all three arms across 4,320 timings and 360 answer checks, with four distinct answer
digests because `class-exists` and `class-fail` return the same answer.

| Forced streaming, 10.5M quads, one Rayon thread | Base (ms) | Cand (ms) | Cand / base | Off (ms) | On (ms) | On / off |
|---|---:|---:|---:|---:|---:|---:|
| `class-exists` (control) | 29.37 | 29.47 | 1.0031 | 29.35 | 29.38 | 1.0009 |
| `class-fail` | 76.12 | 76.71 | 1.0078 | 76.71 | 76.75 | 1.0005 |
| `knows-exists` | 169.22 | 130.64 | **0.7720** | 165.74 | 130.60 | **0.7880** |
| `knows-fail` | 197.15 | 145.41 | **0.7375** | 194.07 | 145.37 | **0.7491** |
| `knows-mixed` | 646.09 | 603.50 | **0.9341** | 641.95 | 602.85 | **0.9391** |

*Measured on `atlas`.*

All three `knows-*` queries improved in every round of both comparisons. The same-binary
check of the baseline against itself ranged from 0.9991 to 1.0008 across all five queries
with every round-paired 95% interval containing 1, and `class-exists` included 1 in both
comparisons. Streamed `class-fail` rose by 0.59 ms or 0.78% against the baseline, with a
round-paired 95% ratio interval of 1.0060 to 1.0112, while its switch on/off ratio was
1.0005 with an interval of 0.9976 to 1.0074; item 1143 holds that binary-level cost.

A quiet comparison on `forge` then qualified forced streaming and automatic execution
against eager execution on the same 10.5M-quad store with one Rayon thread,
`--result-cache-mb 0`, server pinned to performance CPU 2 and client pinned to performance
CPU 4, six A, B, B, A rounds and twelve timed requests per query per process (144 timed
samples per mode, query and arm). Both the baseline and the candidate enabling automatic
admission for eligible single-key merge `OPTIONAL` conditions holding `EXISTS` stayed
below the `1.10` threshold in every round across all three `knows-*` queries, with
identical checked answer digests across all 360 answer checks. Each arm timed its own
interleaved eager denominator, so the forced-streaming and automatic-mode arms are
reported separately below.

| Forced streaming vs. eager (`forge`, 10.5M quads, 1 thread) | Base eager (ms) | Base stream (ms) | Base stream / eager (round range) | Cand eager (ms) | Cand stream (ms) | Cand stream / eager (round range) |
|---|---:|---:|---:|---:|---:|---:|
| `knows-fail` | 148.27 | 145.42 | **0.9807** (0.9802–0.9851) | 154.28 | 153.62 | **0.9957** (0.9949–0.9985) |
| `knows-exists` | 105.19 | 112.55 | **1.0700** (1.0663–1.0731) | 104.15 | 113.10 | **1.0859** (1.0783–1.0886) |
| `knows-mixed` | 538.50 | 569.97 | **1.0584** (1.0546–1.0658) | 544.89 | 579.35 | **1.0632** (1.0613–1.0643) |
| `class-exists` (hash control) | 26.75 | 29.37 | 1.0978 (1.0944–1.1131) | 26.59 | 29.35 | 1.1037 (1.0999–1.1056) |
| `class-fail` (hash control) | 76.37 | 76.09 | 0.9963 (0.9920–0.9991) | 79.80 | 84.99 | 1.0650 (1.0221–1.0877) |

| Automatic vs. eager on candidate (`forge`, 10.5M quads, 1 thread) | Cand eager (ms) | Cand auto (ms) | Cand auto / eager (round range) | Round 95% CI | `auto` route |
|---|---:|---:|---:|---:|---|
| `knows-fail` | 153.91 | 153.53 | **0.9975** (0.9931–1.0015) | 0.9947–1.0001 | cursor `[merge on ?p]` |
| `knows-exists` | 104.25 | 113.11 | **1.0850** (1.0836–1.0871) | 1.0840–1.0870 | cursor `[merge on ?p]` |
| `knows-mixed` | 545.16 | 581.56 | **1.0668** (1.0621–1.0691) | 1.0627–1.0684 | cursor `[merge on ?p]` |
| `class-exists` (hash control) | 26.60 | 26.55 | **0.9983** (0.9953–1.0000) | 0.9965–0.9995 | eager `[flat hash table]` |
| `class-fail` (hash control) | 79.76 | 81.72 | 1.0246 (1.0228–1.0258) | 1.0234–1.0256 | cursor `[hash join]` |

*Measured on `forge` (see [Run environment](#run-environment)).*

Executed plans archived under `cand-plans/` confirm that automatic execution routes
`knows-exists`, `knows-mixed` and `knows-fail` through the native streaming conditional
merge (`OptionalJoin ... [merge on ?p]`, `materializes: false`) and keeps non-mergeable
`class-exists` eager (`0.9983` against forced eager, avoiding its `1.1037` streamed hash
cost). This closes item 570; item 854 tracks recovering the two accepted default-route
costs on `knows-exists` (`1.0850`) and `knows-mixed` (`1.0668`).

Spill was measured with the cursor under a 64 MiB budget and the eager run unlimited, at
10.5M, with the spill directory on the instance's local disk.

| 10.5M, ms | Eager, unlimited | Cursor with spill, 64 MiB, 1 thread | Eager, 8 threads | Cursor with spill, 64 MiB, 8 threads |
|---|---:|---:|---:|---:|
| `order-by-full`, 1.02M rows by name | 773 | **658** | **238** | 535 |
| ORDER BY age then person, 1M rows | 1,677 | **1,294** | **298** | 563 |
| ORDER BY an expression, 1M rows | 1,809 | **1,297** | **307** | 600 |
| GROUP BY person, 833,177 groups | **127** | 195 | **124** | 205 |
| DISTINCT over a UNION, 986,333 rows | 56 | **51** | 69 | **56** |

*Measured on a Namespace instance (see [Run environment](#run-environment)).*

The spilling sorts held 45 to 54 MB in the ledger, where the in-memory cursor sort held 580
to 708 MB and the eager sort reported 31 MB. The merge runs on one thread, so a spilling
sort is faster than eager execution at one thread and about twice as slow at eight. The
grouping held 38 MB against 130 MB eagerly and took 1.5 to 1.7 times as long, and at
16 MiB it held 11 MB and took 2.8 times as long. DISTINCT held 14.5 MB against 152 MB, and
at 16 MiB 4.4 MB at 1.7 times the eager time. A budget near a tenth of the state's size
thus costs 1.7 to 2.8 times the time, and one near half of it costs little.

The same probe ran four queries on forge under a budget beside the
unlimited cursor and eager execution, and checked that the spilled rows matched the eager
ones. It ran at 10.5M with eight threads and batches of 4,096 rows, and the table gives
the median of two runs in the order A, B, B, A, each of which timed three rounds after
one warm-up round. The last column is the bytes one execution wrote. The
spill directory was on the local disk.

| 10.5M, ms | Eager | Cursor, unlimited | Cursor, 16 MiB | Cursor, 4 MiB | Written at 4 MiB |
|---|---:|---:|---:|---:|---:|
| `ordered-join`, a grouping above a spilled join, 917,941 groups | **200** | 271 | 708 | 1,498 | 100.9 MB |
| `distinct-order`, `SELECT DISTINCT … ORDER BY`, 917,941 rows | **589** | 606 | 824 | 1,483 | 24.9 MB |
| `optional`, OPTIONAL with a filter, 490,540 rows | **134** | 159 | 201 | 359 | 21.7 MB |
| `minus`, MINUS with a filter, 76,559 rows | **13** | 31 | 41 | 108 | 6.0 MB |

*Measured on Forge; the eager column is from the unlimited runs (see
[Run environment](#run-environment)).*

The unlimited cursors held 366 MB for `ordered-join`, 980 MB for `distinct-order`,
185 MB for `optional` and 54 MB for `minus`. Every spilled run stayed within its
budget, closed with no reserved spill bytes and left its spill directory empty, and
the cursor's rows matched the eager rows in all 88 runs. The earlier baseline took
16,370 ms and wrote 444 MB for `ordered-join` under 4 MiB, because each scan kept a
decoded block charged after it ended and the grouping then ran one group per pass.
Releasing the finished operators took 1,498 ms and 101 MB. A DISTINCT over input
ordered on its first column, `SELECT DISTINCT ?s ?o { ?s ?p ?o }` over 10,527,312 rows,
took 174 ms and 1.2 MB in the cursor where the base cursor took 800 ms and 479 MB and
the eager plan 959 ms. `--spill encrypted` added 0% to 7% to the bytes written and
1% to 11% to the times of the cells under 4 and 16 MiB. In the Namespace skew check,
a join of 29.2M rows where one key holds nine tenths of each input took 681 ms under
1 MiB as a block nested loop, against 487 ms for the unlimited cursor, which held
34.3 MB, and 631 ms eagerly.

Spill is on in `serve`. A comparison of `serve --spill on` and `serve --spill off` on one
build, with one Rayon thread, eight rounds of 20 requests per query in the order A, B,
B, A and the sides swapped in a second run, returned the same answers to all 30 queries of
the synthetic suite at 10.5M. Spill on over spill off had server geometric means of 0.991
and 0.995 and client geometric means of 1.000 in both runs. No query of 1 ms or more
changed by more than 1.5%.

<a id="parallel-cursor-filters"></a>

#### Parallel cursor filters

A cursor filter over an index scan reads the scan in morsels
of whole blocks and filters each morsel in parallel
([X05](../../specs/X05-streaming-query-execution.md#parallel-cursor-filters-2026-10-18)). The
table gives the cursor's time divided by the eager time over 10.5M triples, the median of
seven rounds, reading every row.

| Ratio of streaming to eager | 8 threads | 1 thread |
|---|---:|---:|
| CONTAINS on names, 49,837 rows | **0.91** | 1.00 |
| REGEX on subject IRIs, 1,000 rows | 1.08 | 1.15 |
| STRSTARTS on names, 49,837 rows | **0.94** | **0.90** |
| LANGMATCHES on titles, 500,000 rows | **0.95** | **0.88** |

*Measured on a Namespace instance (see [Run environment](#run-environment)).*

The cursor's ledger peaked at 13.5 MB for the CONTAINS filter with eight threads, against
15.6 MB eagerly, and at 6.2 MB with one thread, since each worker holds its own morsel
scratch. The cursor's range top-k reads the parts of its range without value order in
parallel morsels and keeps only its best rows
([X05](../../specs/X05-streaming-query-execution.md#streaming-range-top-k-2026-10-18)). Over the
salaries above 150,000 at 10.5M it takes 0.89 to 1.06 times its eager time at eight threads
and 0.88 at one, with a ledger peak of 6.6 to 7.1 MB at eight threads and 3.5 MB at one. In
native JSON at one thread, the STRSTARTS filter over names takes 1.01 to 1.03 times its
eager time and the streamed name scan of 1.02M rows 0.88 to 0.90 times
([X05](../../specs/X05-streaming-query-execution.md#native-json-of-a-streamed-filter-2026-10-18)).

In the JVM binding comparison at 1.05M on forge, the JNI export of 500,000 rows takes
130 ms in automatic mode against 126 ms eagerly on disk and 129 ms against 124 ms in
memory. No other query, `find`, `contains` or `getProperty` moved by more than run-to-run
noise between the modes, and the small-query latencies at one thread stayed within 2%.

**mimalloc** keeps freed memory in per-thread heaps, and the server hands idle memory back
to the OS after a second (`--idle-release-ms`). On the development laptop, a fresh 10.5M
server with mimalloc held 920 MiB after concurrent rounds against 838 MiB for glibc with
idle release, and peaked at 1,682 MiB against 1,439 MiB. In exchange it served 190 q/s
against 144, and `star-join` took 38 ms against 72 ms. The bindings make the same choice
case by case. The Python package and the JVM library use mimalloc, which raises the
Python benchmark process's peak RSS by about 20% and a mixed JVM run's from 653 to
962 MiB. The Node.js addon uses mimalloc as well, because single adds, bulk adds and
`has()` took 15 to 20% less time with it, and the process keeps more memory in exchange
([P05](../../specs/P05-node-bindings.md#outcome)).

The server and the bindings call mimalloc through its plain entry points for buffers
aligned to 8 bytes or less (`crates/sparkles-alloc`). The aligned entry point, which the
`mimalloc` crate uses for every request, puts a power-of-two buffer of 64 KiB or more into
the next size class, so a full decoded block column of 256 KiB would take 320 KiB. The X08
A1 gate measured the difference with ten datasets of 1.05M triples, after the suite ran
against each, three repeats each and medians below. `scripts/x08-gates/a1.sh` reproduces
it.

| `--cache-mb` | Datasets | Cache bytes | `RssAnon`, aligned entry | `RssAnon`, plain entry | VmRSS, aligned entry | VmRSS, plain entry |
|--:|--:|--:|--:|--:|--:|--:|
| 256 | 1 | 60.6 MiB | 132.5 MiB | 120.7 MiB | 195.7 MiB | 176.5 MiB |
| 256 | 10 | 379 MiB | 572.5 MiB | 492.9 MiB | 702.8 MiB | 612.8 MiB |
| 32 | 1 | 44.2 MiB | 120.7 MiB | 111.0 MiB | 184.2 MiB | 167.5 MiB |
| 32 | 10 | 160 MiB | 274.8 MiB | 264.5 MiB | 405.3 MiB | 387.3 MiB |

*Measured on forge.*

Most of the cache bytes at `--cache-mb 32` belong to the result cache, which is sized
separately and whose heap stays about 1.2 times the bytes it counts. [Roadmap](../../ROADMAP.md)
item 88 covers that overhead.

<a id="compression-105m-triples"></a>

### Compression of exports and backups

HTTP responses and backups can be compressed. Times are hyperfine means over 5 runs at
10.5M, including `curl`, and server CPU is the server's user and system time per request.

| Response | Encoding | Bytes | Ratio | Wall (s) | Server CPU (s) |
|---|---|---:|---:|---:|---:|
| Full N-Quads export | identity | 1,121,335,687 | 1.00 | 5.141 | 5.427 |
| | gzip-6 | 74,937,009 | 14.96 | 9.478 | 14.745 |
| | br-4 | 96,641,420 | 11.60 | 5.295 | 10.453 |
| | zstd-3 | 83,261,471 | 13.47 | 5.139 | 6.650 |
| | zstd-1 | 79,063,209 | 14.18 | 5.145 | 6.325 |
| `SELECT * … LIMIT 500000` as TSV | identity | 45,411,223 | 1.00 | 0.089 | 0.253 |
| | gzip-6 | 2,919,848 | 15.55 | 0.432 | 0.672 |
| | br-4 | 3,490,551 | 13.01 | 0.266 | 0.517 |
| | zstd-3 | 3,134,195 | 14.49 | 0.093 | 0.307 |
| | zstd-1 | 2,905,885 | 15.63 | 0.093 | 0.290 |

zstd streams the export as fast as identity at a 13–14× smaller size, while gzip takes
about 1.8× the wall time and 2.7× the server CPU. `/$/backup` writes an N-Quads dump to a
file, medians of 3 runs:

| Codec | Seconds | Size |
|---|---:|---:|
| none | 5.66 | 1,121.3 MB |
| gzip-6 | 45.11 | 74.9 MB |
| zstd-3 | 9.70 | 81.5 MB |
| brotli-5 | 17.69 | 119.0 MB |
| lz4 | 6.12 | 161.9 MB |

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Server memory and index size (1.05M and 10.5M) | `forge` | Sparkles `6699f27d` (2026-10-23); peers 2026-10-18 to 2026-10-19 | [Synthetic results](../synthetic/RESULTS.md) |
| Streaming vs. eager probe (10.5M) | `forge` | 2026-10-17 | [X05 streaming parity](../../specs/X05-streaming-query-execution.md#streaming-parity-2026-10-17) |
| Batch kernels and 64 MiB spill (1.05M and 10.5M) | 8-vCPU AMD EPYC Namespace instance | 2026-10-17 | Inline probe output |
| Skewed 29.2M join spill and parallel cursor filters | 8-vCPU AMD EPYC Namespace instance | 2026-10-18 | [X05 parallel cursor filters](../../specs/X05-streaming-query-execution.md#parallel-cursor-filters-2026-10-18) |
| DISTINCT on charged buffers (1.05M) | `forge` (1 Rayon thread) | Base `74f229b9` vs. charged `62f72e53`, 2026-11-20 | [charged-distinct-2026-11-20](records/charged-distinct-2026-11-20/README.md) |
| Groupings with EXISTS (1.05M and 10.5M) | 8-vCPU AMD EPYC Namespace instance | 2026-10-23 | Inline A/B output |
| BIND/OPTIONAL EXISTS key set (10.5M) | 8-vCPU AMD EPYC Namespace instances | Before `4bd70845` vs. after `ec6cd326`, 2026-11-01 | Inline A/B output |
| Nested EXISTS in expressions (10.5M) | `atlas` (13th-gen Intel Core i5-13500, 1 Rayon thread) | Base `8baa5686` vs. nested `c092dddf`, 2026-11-18 | [exists-nested-2026-11-18](records/exists-nested-2026-11-18/README.md) |
| Conditional merge OPTIONAL (10.5M) | `atlas` (1 Rayon thread) | Hashing base `bc647108` vs. merge `ca1532ba`, 2026-11-19 | [exists-optional-2026-11-19](records/exists-optional-2026-11-19/README.md) |
| `merge_pair_conditions` A/B (10.5M) | `atlas` (quiet, 1 Rayon thread) | Base `fc7b0bb9` vs. merged candidate (`445a7f11` into `fc7b0bb9`, tree `40c5aaaf`) | [conditional-merge-atlas-445a7f11](records/conditional-merge-atlas-445a7f11/README.md) |
| Conditional merge automatic admission (10.5M) | `forge` (quiet, CPU 2/4 pinned, binaries built on `wally`) | Base `92db6953` vs. candidate (`rustc 1.99.1`, `mbx 1.31.0`), 2026-12-01 | [conditional-merge-forge-2026-12-01](records/conditional-merge-forge-2026-12-01/README.md) |
| Bounded spill probe (4 MiB and 16 MiB) | `forge` (8 threads) | Base `d65eaf40` vs. release-on-finish `8ca35daa` | Inline probe output |
| `serve --spill on` vs. `--spill off` (10.5M) | `forge` (1 Rayon thread) | Sparkles `890c60ef` | Inline A/B output |
