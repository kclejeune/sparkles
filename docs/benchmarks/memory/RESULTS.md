---
description: Published memory and disk measurements for Sparkles across index, cache and execution settings.
---

# Memory and disk results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Memory and disk

Memory benchmarks measure server RAM, on-disk index sizes, decoded-block cache sizing, streaming versus eager execution, external disk spill and compression codecs. Sparkles trades resident memory (decoded-block cache, eager execution and mimalloc) for
query speed, using more RAM than QLever and less than Jena and Oxigraph on most reference runs. Result
caching (`--result-cache-mb`, 256 MiB default shared across datasets, 64 MiB in `small`)
was off throughout. See [Run environment](#run-environment) for revisions and records.

### External sort memory

The [X19 audit](README.md#external-sort-audit) on `wally` found the same
readings under both reallocation rules. All sizes are bytes. The two gap
columns give the largest heap excess over the ledger during and after a
pull. The ledger stayed below the heap after every pull. Each gap must
stay within 16 KiB, and the ledger peak must stay within 64 KiB of five
quarters of the heap peak.

| Case | Account | Batch rows | During | After | Heap peak | Ledger peak |
|---|---|---:|---:|---:|---:|---:|
| Full sort | local | 256 | 8,683 | 8,019 | 621,074 | 702,566 |
| First read | local | 256 | 6,139 | 1,849 | 621,074 | 702,566 |
| Full sort | local | 4,096 | 6,395 | 5,731 | 579,337 | 759,230 |
| First read | local | 4,096 | 5,995 | 1,849 | 579,337 | 759,230 |
| Full sort | granted | 256 | 8,915 | 8,251 | 621,306 | 702,566 |
| First read | granted | 256 | 6,371 | 2,081 | 621,306 | 702,566 |
| Full sort | granted | 4,096 | 6,627 | 5,963 | 579,569 | 759,230 |
| First read | granted | 4,096 | 6,227 | 2,081 | 579,569 | 759,230 |
| Deep offset | local | 256 | 6,936 | 6,400 | 622,492 | 703,699 |
| Deep offset | local | 4,096 | 6,280 | 1,800 | 580,431 | 759,907 |
| Deep offset | granted | 256 | 7,168 | 6,632 | 622,724 | 703,699 |
| Deep offset | granted | 4,096 | 6,512 | 2,032 | 580,663 | 759,907 |
| Sparse vocabulary | local | 4,096 | 6,523 | 5,859 | 584,002 | 756,486 |
| Sparse vocabulary | granted | 4,096 | 6,755 | 6,091 | 584,234 | 756,486 |

On the full sort and deep offset fixtures before the change, the largest
heap excess during a pull was 87,880 bytes and the largest ledger excess
afterward was 258,330 bytes. The 4,096-row full sort peaked at 2,008,486
charged bytes.
Both the original sorter at `55cfccef0` and the revised sorter returned
all 4,096 ordered keys in the separate budget sweep at every 16 KiB step
from 64 through 512 KiB. Both refused the three lower steps.

On quiet `atlas` (1 pinned thread, 6 A,B,B,A rounds, `55cfccef0` vs `b6365e2e8`), 2 MiB spilled
external sorts improved on `order-by-few-keys` (`0.9054` insn, `0.876` CPU) and
`order-by-many-keys` (`0.7372` insn, `0.715` CPU); `order-by-expr-spill` stayed flat
(`0.9982` insn, `1.016` CPU). A 3-pair bisect (4 A,B,B,A rounds, 20 requests) isolated
all unbounded increases to Batch 20B (`55cfccef0..b802e9941`, item 1754, leading candidate
`Vocab::decode_block_with` in `d9aa59fdc`). Isolated item 1193 (`b802e9941..3d6b3da29`)
and post-20A (`3d6b3da29..b6365e2e8`) returned 0/8 flags (`clean`): `order-by-full`
`0.9997`/`0.9996` (`1.0000`/`1.0000` post-20A) and `distinct-join` `1.0000`/`0.9991`
(`1.0000`/`1.0001` post-20A). Elapsed-time A/B on `b802e9941` vs `3d6b3da29` (2.8% spread,
0.00% steal) measured `distinct-join` `1.279` to `1.276 ms` exec (`0.998`; wall `2.904` to
`2.901 ms`, `0.999`) and `order-by-full` `15.928` to `15.710 ms` exec (`0.986`; wall
`49.240` to `49.225 ms`, `1.000`), with `0.992` exec and `0.999` wall geomeans. Full
tables live in the
[quiet atlas external sort summary](../synthetic/RESULTS.md#quiet-atlas-instruction-counts-and-external-sort-timings).

### Server memory and index size

Resident sets (`VmRSS` / `VmHWM`) and on-disk index sizes from the synthetic suite (lower
is better). Fluree has no post-query reading at 10.5M because it was OOM-killed at the
12 GiB cap.

| 1.05M triples | sparkles | jena-fuseki | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| RSS 2 s after start (MiB) | 205 | 251 | 38 | 48 | **23** |
| RSS after every query ran once (MiB) | 341 | 1092 | 172 | 2291 | **75** |
| RSS after the run (MiB) | 448 | 1882 | **310** | 3077 | 1231 |
| Peak RSS during throughput (MiB) | 522 | 1889 | **339** | 3077 | 1241 |
| Index size on disk | **25 MiB** | 132 MiB | 26 MiB | 37 MiB | 147 MiB |

| 10.5M triples | sparkles | jena-fuseki | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| RSS 2 s after start (MiB) | 221 | 256 | 47 | 257 | **27** |
| RSS after every query ran once (MiB) | 598 | 3510 | 528 | — | **408** |
| RSS after the run (MiB) | **697** | 4923 | 795 | 2357 | 2074 |
| Peak RSS during throughput (MiB) | 1007 | 4930 | **939** | 2445 | 2074 |
| Index size on disk | **254 MiB** | 1.3 GiB | 276 MiB | 398 MiB | 1.4 GiB |

At 1.05M and 10.5M, 59 MiB and 288 MiB of Sparkles' post-run RSS belong to the block cache.

| DBpedia, 1.24B lines | sparkles | qlever | fluree |
|---|---:|---:|---:|
| Server RSS after the run (MiB) | 4,286 | **1,426** | killed at 14 GiB |
| Index size on disk | **25.8 GiB** | 33.4 GiB | 69.7 GiB |

DBpedia RSS is not directly comparable: Sparkles `mmap`s its index (so clean reclaimable
file pages count toward RSS), whereas QLever uses `pread` (excluded from RSS).

### Memory and the speed it buys

Block-cache sweep on 10.5M triples (`--cache-mb`, 1 GiB default, 256 MiB in the `small`
profile). Turning the cache off drops RSS below QLever at a 46% throughput / 3.4× suite
cost, while 256 MiB matches 1 GiB speed here because the working set is 378 MiB. The
`small` profile stays within 1% of default geometric means at 1.05M, 10.5M and DBpedia
50M ([memory study](../../specs/X08-disk-spill-and-server-memory.md#small-profile-retune-and-the-phase-1a-control-item-97-2026-10-23)).

| Block cache | Probe RSS after the queries | Probe peak RSS | Suite RSS after the run | Held by the cache | Throughput (q/s) | Sum of 28 query means |
|---|---:|---:|---:|---:|---:|---:|
| 0 MiB | **150 MiB** | **614 MiB** | **304 MiB** | **0 MiB** | 127 | 3,548 ms |
| 256 MiB | 577 MiB | 985 MiB | 713 MiB | 255 MiB | **237** | **1,056 ms** |
| 1024 MiB (default) | 724 MiB | 1101 MiB | 851 MiB | 378 MiB | 234 | 1,058 ms |
| 4096 MiB | 724 MiB | 1121 MiB | 849 MiB | 378 MiB | 231 | **1,056 ms** |

#### Machine code in the resident set

`serve` reads its machine code into the page cache at start and maps only what requests run.
Mapping all 196 MiB of it raised the peak under 16 readers, as an `atlas` comparison of
binaries that differ in one byte shows. These figures are separate from the Forge table above.

| 10.5M triples, `atlas`, 16 readers | Code mapped at start | Code read ahead |
|---|---:|---:|
| Peak RSS | 960 MiB | **875 MiB** |
| Idle RSS after start | 284 MiB | **156 MiB** |
| Throughput (q/s) | 189.5 | 193.0 |
| First `path-plus` after a start | **1.18 ms** | 1.25 ms |

The quiet `forge` Intel A/B (`i5-13500`, `CARGO_PROFILE_RELEASE_DEBUG=0`, `e50990dc8`
against `aa28c2301`) is reported separately from the `atlas` table above.

| 10.5M triples, quiet `forge`, 8 shuffled rounds | `e50990dc8` | `aa28c2301` |
|---|---:|---:|
| Peak RSS (min to max) | 1,157 MiB (1,103 to 1,199) | **1,048 MiB** (1,036 to 1,083) |
| Mean RSS | 1,101 MiB | **999 MiB** |
| File RSS | 277 MiB | **165 MiB** |
| Anon RSS | 883 MiB | 884 MiB |
| Idle RSS after start | 299 MiB | **180 MiB** |
| Throughput (q/s) | 216.2 | 215.8 |
| Latency p50 / p99 | 70.0 / 121.4 ms | 69.6 / 121.3 ms |

In 28 paired first-request rounds on quiet `forge`, ready time fell from 79 to 83 ms down
to 69 to 71 ms. `path-plus` moved from 3.016 to 3.158 ms (paired median difference
`+0.244 ms`, 95% CI `-0.085` to `+0.447 ms`) and `count-all` from 2.470 to 2.580 ms
(`+0.056 ms`, 95% CI `-0.054` to `+0.256 ms`), both within noise. `values-star` moved from
4.772 to 5.100 ms (`+0.656 ms`, 95% CI `+0.120` to `+0.978 ms`), tracked under item 572.

#### Streaming execution

The [current policy](../../features/sparql-and-execution.md) streams reads by
default. The tables below come from an earlier hybrid policy (fresh Forge processes at
10.5M, [study](../../specs/X05-streaming-query-execution.md#streaming-parity-2026-10-17)).
Streamed answers truncated by a display `send` cap omit total row counts.

| 10.5M, one request | Eager | Automatic |
|---|---:|---:|
| Full scan, first 10 rows, allocation estimate | 241.0 MiB | **1.0 to 1.1 MiB** |
| Full scan, first 10 rows, server peak RSS | 804 MiB | **63 to 66 MiB** |
| Full scan, first 10 rows, wall time | 240 to 320 ms | **2 to 5 ms** |
| Full scan, 10.5M rows as TSV, server peak RSS | 881 to 889 MiB | **580 to 582 MiB** |
| Full scan, 10.5M rows as TSV, wall time | 5.20 to 5.69 s | 4.87 to 5.46 s |
| Name scan, 1.02M rows, allocation estimate | 16.3 MB | **5.0 MB** |
| Name scan, 1.02M rows, server peak RSS | 140 MiB | **121 MiB** |

In-process streaming/eager time ratios on Forge (under 1 means streaming is faster):

| 10.5M, ratio of streaming to eager | 12 threads | 1 thread |
|---|---:|---:|
| TSV, 500,000 rows | **0.86** | **0.83** |
| TSV, name scan of 1.02M rows | **0.89** | **0.91** |
| Range top-k, rows only | 1.56 | **0.94** |
| Expression ordering, rows only | 1.08 | **0.89** |
| Substring filter, rows only | 1.45 | 1.02 |
| Regular expression filter, rows only | 1.50 | 1.07 |

In-process and HTTP TSV scan times on Forge (HTTP includes a ~1.97 ms client floor):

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

#### Batch kernels and disk spill

In-process streaming/eager ratios on a Namespace instance (under 1 means streaming is
faster). Grouped queries stream faster at lower memory (`optional-count` 2.2 vs 19.8 MB,
`distinct-join` 2.6 vs 102.1 MB), while unspilled cursor sorts hold decoded keys (580 vs
31 MB eagerly).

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

#### Automatic EXISTS

Key-set `EXISTS`/`NOT EXISTS` and conditional `OPTIONAL` A/B runs (1 Rayon thread,
matching answers across modes). Namespace ABBA runs:

| Ratio of automatic to eager | 1.05M | 10.5M |
|---|---:|---:|
| `not-exists-knows`, COUNT of `knows` edges without a reverse edge | **0.91** | **0.68** |
| `not-exists`, the bench query | 0.96, eager at this size | **0.96** |
| `exists-join`, the bench query | 1.01, eager at this size | **0.98** |
| `exists-group`, a grouped COUNT over FILTER EXISTS, top 10 | 1.01 | 0.99 |

| 10.5M, ms | Automatic | Eager | Streamed |
|---|---:|---:|---:|
| `exists-bind`, researchers grouped by BIND(EXISTS { ?p `ex:authorOf` ?d }) | 8.4 | 8.8 | **7.7** |
| `exists-bind-join`, students grouped by BIND(NOT EXISTS) on the city of their advisor's employer | 7.4 | 7.9 | **7.3** |
| `exists-optional`, students with an OPTIONAL advisor who wrote a paper | 12.9 | **12.5** | 57.4 |
| `optional-filter`, the same OPTIONAL with a plain FILTER condition | 40.8 | **12.3** | 45.9 |
| `exists-if`, an EXISTS inside IF, evaluated per key | 4,364 | **4,245** | 4,982 |

Atlas runs measure 1-thread nested `EXISTS` and sorted-merge conditional `OPTIONAL` (`UNION` patterns evaluate per distinct outer key, and rarely taken `IF` branches still probe).

| 10.5M, ms | Eager | Streamed |
|---|---:|---:|
| `exists-agg`, SUM(IF(EXISTS { ?p `ex:authorOf` ?d }, 1, 0)) over researchers | 16.0 | **14.7** |
| `not-exists`, the bench query | **17.1** | 17.2 |
| `exists-bind`, as in the table above | 12.5 | **12.2** |
| `exists-bind-join`, as in the table above | 10.7 | **10.4** |
| `exists-union`, a COUNT over FILTER EXISTS of a UNION, which has no key set | **2,125** | 2,174 |
| `exists-union-bind`, a grouping by BIND(EXISTS) of a UNION | **1,538** | 1,545 |

| 10.5M, ms | Eager | Streamed |
|---|---:|---:|
| `optional-filter`, students with an OPTIONAL advisor that is not `ex:nobody`, counted | 27.2 | **19.3** |
| `optional-cond`, the advisors of students other than `ex:x`, listed | **18.6** | 19.4 |
| `exists-optional`, students with an OPTIONAL advisor who wrote a paper, counted | 21.7 | **19.7** |
| `knows-fail`, an OPTIONAL `foaf:knows` whose FILTER fails every pair | **150** | 198 |
| `knows-exists`, the same OPTIONAL with FILTER EXISTS on the friend | **133** | 181 |
| `knows-mixed`, the same OPTIONAL with a FILTER that ORs a comparison and a NOT EXISTS | **547** | 647 |
| `class-fail`, a conditional OPTIONAL that hashes in both modes | 83.0 | **77.7** |
| `class-exists`, the same with FILTER EXISTS | 38.5 | **32.5** |

Enabling `merge_pair_conditions` (default on) evaluates single-key merge `OPTIONAL` filters before copying rows across Atlas 1-thread ABBA runs and Forge pinned-core qualification against eager execution (`class-exists` stays eager under automatic admission).

| Forced streaming, 10.5M quads, one Rayon thread | Off (ms) | On (ms) | On / off |
|---|---:|---:|---:|
| `class-exists` (control) | 29.35 | 29.38 | 1.0009 |
| `class-fail` | 76.71 | 76.75 | 1.0005 |
| `knows-exists` | 165.74 | 130.60 | **0.7880** |
| `knows-fail` | 194.07 | 145.37 | **0.7491** |
| `knows-mixed` | 641.95 | 602.85 | **0.9391** |

| Forced streaming vs. eager (`forge`, 10.5M quads, 1 thread) | eager (ms) | stream (ms) | stream / eager (round range) |
|---|---:|---:|---:|
| `knows-fail` | 154.28 | 153.62 | **0.9957** (0.9949–0.9985) |
| `knows-exists` | 104.15 | 113.10 | **1.0859** (1.0783–1.0886) |
| `knows-mixed` | 544.89 | 579.35 | **1.0632** (1.0613–1.0643) |
| `class-exists` (hash control) | 26.59 | 29.35 | 1.1037 (1.0999–1.1056) |
| `class-fail` (hash control) | 79.80 | 84.99 | 1.0650 (1.0221–1.0877) |

| Automatic vs. eager (`forge`, 10.5M quads, 1 thread) | eager (ms) | auto (ms) | auto / eager (round range) | Round 95% CI | `auto` route |
|---|---:|---:|---:|---:|---|
| `knows-fail` | 153.91 | 153.53 | **0.9975** (0.9931–1.0015) | 0.9947–1.0001 | cursor `[merge on ?p]` |
| `knows-exists` | 104.25 | 113.11 | **1.0850** (1.0836–1.0871) | 1.0840–1.0870 | cursor `[merge on ?p]` |
| `knows-mixed` | 545.16 | 581.56 | **1.0668** (1.0621–1.0691) | 1.0627–1.0684 | cursor `[merge on ?p]` |
| `class-exists` (hash control) | 26.60 | 26.55 | **0.9983** (0.9953–1.0000) | 0.9965–0.9995 | eager `[flat hash table]` |
| `class-fail` (hash control) | 79.76 | 81.72 | 1.0246 (1.0228–1.0258) | 1.0234–1.0256 | cursor `[hash join]` |

Disk spill runs on Namespace compare a 64 MiB cursor budget against unlimited eager execution. Single-threaded sort merges run slower than 8-thread eager execution, while budgets near half of state size add little overhead.

| 10.5M, ms | Eager, unlimited | Cursor with spill, 64 MiB, 1 thread | Eager, 8 threads | Cursor with spill, 64 MiB, 8 threads |
|---|---:|---:|---:|---:|
| `order-by-full`, 1.02M rows by name | 773 | **658** | **238** | 535 |
| ORDER BY age then person, 1M rows | 1,677 | **1,294** | **298** | 563 |
| ORDER BY an expression, 1M rows | 1,809 | **1,297** | **307** | 600 |
| GROUP BY person, 833,177 groups | **127** | 195 | **124** | 205 |
| DISTINCT over a UNION, 986,333 rows | 56 | **51** | 69 | **56** |

Bounded spill runs on Forge used 8 threads. All 88 runs matched eager answers and removed their spill files, `--spill encrypted` added 0–7% bytes and 1–11% time, and `serve --spill on` vs `off` produced server geometric means of 0.991 to 0.995 across 30 queries.

| 10.5M, ms | Eager | Cursor, unlimited | Cursor, 16 MiB | Cursor, 4 MiB | Written at 4 MiB |
|---|---:|---:|---:|---:|---:|
| `ordered-join`, a grouping above a spilled join, 917,941 groups | **200** | 271 | 708 | 1,498 | 100.9 MB |
| `distinct-order`, `SELECT DISTINCT … ORDER BY`, 917,941 rows | **589** | 606 | 824 | 1,483 | 24.9 MB |
| `optional`, OPTIONAL with a filter, 490,540 rows | **134** | 159 | 201 | 359 | 21.7 MB |
| `minus`, MINUS with a filter, 76,559 rows | **13** | 31 | 41 | 108 | 6.0 MB |

#### Parallel cursor filters

Namespace streaming/eager ratios for parallel block-morsel filters (7-round medians,
[study](../../specs/X05-streaming-query-execution.md#parallel-cursor-filters-2026-10-18)):

| Ratio of streaming to eager | 8 threads | 1 thread |
|---|---:|---:|
| CONTAINS on names, 49,837 rows | **0.91** | 1.00 |
| REGEX on subject IRIs, 1,000 rows | 1.08 | 1.15 |
| STRSTARTS on names, 49,837 rows | **0.94** | **0.90** |
| LANGMATCHES on titles, 500,000 rows | **0.95** | **0.88** |

Sparkles and its bindings use **mimalloc** (`--idle-release-ms` 1 s) for higher throughput at roughly 10–30% higher resident memory (a laptop 10.5M check measured 190 vs 144 q/s and 920 vs 838 MiB RSS against glibc, and [Node.js bindings](../../specs/P05-node-bindings.md#outcome) covers binding memory). Routing $\le 8$-byte-aligned buffers through mimalloc's plain entry points (`crates/sparkles-alloc`) avoids power-of-two size-class rounding on 256 KiB decoded block columns (Forge medians via `scripts/x08-gates/a1.sh`, where `--cache-mb 32` is mostly the separate result cache).

| `--cache-mb` | Datasets | Cache bytes | `RssAnon`, plain entry | VmRSS, plain entry |
|--:|--:|--:|--:|--:|
| 256 | 1 | 60.6 MiB | 120.7 MiB | 176.5 MiB |
| 256 | 10 | 379 MiB | 492.9 MiB | 612.8 MiB |
| 32 | 1 | 44.2 MiB | 111.0 MiB | 167.5 MiB |
| 32 | 10 | 160 MiB | 264.5 MiB | 387.3 MiB |

### Compression, 10.5M triples

HTTP export compression (5-run hyperfine means including `curl`; `Full N-Quads export`
`identity` and `zstd-3` refreshed on quiet `forge` build `27b2cd3` via `GET /bench/data`).
`zstd` matches uncompressed wall time at 13–15× smaller payloads while `gzip` adds ~1.8× wall time.

| Response | Encoding | Bytes | Ratio | Wall (s) | Server CPU (s) |
|---|---|---:|---:|---:|---:|
| Full N-Quads export | identity | 1,121,335,687 | 1.00 | 1.981 | — |
| | gzip-6 | **74,937,009** | **14.96** | 9.478 | 14.745 |
| | br-4 | 96,641,420 | 11.60 | 5.295 | 10.453 |
| | zstd-3 | 81,525,243 | 13.75 | **1.967** | — |
| | zstd-1 | 79,063,209 | 14.18 | 5.145 | 6.325 |
| `SELECT * … LIMIT 500000` as TSV | identity | 45,411,223 | 1.00 | **0.089** | **0.253** |
| | gzip-6 | 2,919,848 | 15.55 | 0.432 | 0.672 |
| | br-4 | 3,490,551 | 13.01 | 0.266 | 0.517 |
| | zstd-3 | 3,134,195 | 14.49 | 0.093 | 0.307 |
| | zstd-1 | **2,905,885** | **15.63** | 0.093 | 0.290 |

CLI `sparkles dump` on the same 10.5M store (`27b2cd3` on quiet `forge`, GNU time wall clock and peak RSS):

| Format | Wall (s) | Output size | Peak RSS |
|---|---:|---:|---:|
| TriG | **0.38** | 565.1 MB | 352 MiB |
| N-Quads | 0.68 | 1,121.3 MB | **345 MiB** |
| N-Quads (`zstd-3`) | 0.70 | **81.5 MB** | 363 MiB |

`/$/backup` N-Quads dump medians (3 runs, prior `forge` baseline):

| Codec | Seconds | Size |
|---|---:|---:|
| none | **5.66** | 1,121.3 MB |
| gzip-6 | 45.11 | **74.9 MB** |
| zstd-3 | 9.70 | 81.5 MB |
| brotli-5 | 17.69 | 119.0 MB |
| lz4 | 6.12 | 161.9 MB |

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Server memory and index size Sparkles refresh (1.05M and 10.5M, post-perf build) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `eeff6c3c50d1eb31d43e346b0e168a48d8754e15` (binary SHA-256 `9dbbeaf02ff573f7585cc7a7dcc6041d8cce3b25c7bb738e75705fa7c12dca21`) | [1.05m-record.json](../synthetic/runs/2026-12-29-forge-eeff6c3/1.05m-record.json), [10.5m-record.json](../synthetic/runs/2026-12-29-forge-eeff6c3/10.5m-record.json) |
| Server memory, index size and dump/export Sparkles `27b2cd3` refresh (1.05M, 10.5M, DBpedia 1.24B) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [1.05m-record.json](../synthetic/runs/2026-12-28-forge-27b2cd3/1.05m-record.json), [10.5m-record.json](../synthetic/runs/2026-12-28-forge-27b2cd3/10.5m-record.json), [full-record.json](../dbpedia/runs/2026-12-28-forge-27b2cd3/full-record.json), [dump-export-10.5m-record.json](runs/2026-12-28-forge-27b2cd3/dump-export-10.5m-record.json) |
| Server memory and index size peer baselines (1.05M and 10.5M) | `forge` | Sparkles `6699f27d` (2026-10-23); peers 2026-10-18 to 2026-10-19 | [Synthetic results](../synthetic/RESULTS.md) |
| Streaming vs. eager probe (10.5M) | `forge` | 2026-10-17 | [Streaming parity](../../specs/X05-streaming-query-execution.md#streaming-parity-2026-10-17) |
| Batch kernels and 64 MiB spill (1.05M and 10.5M) | 8-vCPU AMD EPYC Namespace instance | 2026-10-17 | Inline probe output |
| Skewed 29.2M join spill and parallel cursor filters | 8-vCPU AMD EPYC Namespace instance | 2026-10-18 | [Parallel cursor filters](../../specs/X05-streaming-query-execution.md#parallel-cursor-filters-2026-10-18) |
| Groupings with EXISTS (1.05M and 10.5M) | 8-vCPU AMD EPYC Namespace instance | 2026-10-23 | Inline A/B output |
| BIND/OPTIONAL EXISTS key set (10.5M) | 8-vCPU AMD EPYC Namespace instances | Sparkles `ec6cd326`, 2026-11-01 | Inline A/B output |
| Nested EXISTS in expressions (10.5M) | `atlas` (13th-gen Intel Core i5-13500, 1 Rayon thread) | Nested EXISTS `c092dddf`, 2026-11-18 | [exists-nested-2026-11-18](records/exists-nested-2026-11-18/README.md) |
| Conditional merge OPTIONAL (10.5M) | `atlas` (1 Rayon thread) | Merge `ca1532ba`, 2026-11-19 | [exists-optional-2026-11-19](records/exists-optional-2026-11-19/README.md) |
| `merge_pair_conditions` A/B (10.5M) | `atlas` (quiet, 1 Rayon thread) | Merged build (`445a7f11` into `fc7b0bb9`, tree `40c5aaaf`) | [conditional-merge-atlas-445a7f11](records/conditional-merge-atlas-445a7f11/README.md) |
| Conditional merge automatic admission (10.5M) | `forge` (quiet, CPU 2/4 pinned, binaries built on `wally`) | Release build (`rustc 1.99.1`, `mbx 1.31.0`), 2026-12-01 | [conditional-merge-forge-2026-12-01](records/conditional-merge-forge-2026-12-01/README.md) |
| DISTINCT set growth and short runs | `forge` (CPU 2/4 pinned, 1 Rayon thread) | Sparkles `2f5906169` vs `26c671fd2`, 8 A,B,B,A rounds | [distinct-hotpath-2026-12-25](records/distinct-hotpath-2026-12-25/README.md) |
| Machine code in the resident set (10.5M) | `atlas` (shared host, shuffled rounds) | One-byte variants of Sparkles `e50990dc8`, 5 rounds | [code-read-ahead-atlas-2026-12-26](records/code-read-ahead-atlas-2026-12-26/README.md) |
| Bounded spill probe (4 MiB and 16 MiB) | `forge` (8 threads) | Release-on-finish `8ca35daa` | Inline probe output |
| `serve --spill on` vs. `--spill off` (10.5M) | `forge` (1 Rayon thread) | Sparkles `890c60ef` | Inline A/B output |
| External sort instruction counts and CPU timings (unbounded and 2 MiB spill) | `atlas` (Intel Core i5-13500, kernel `7.3.3`, CPU 2/3 pinned, 1 thread) | Sparkles `55cfccef0` vs `b6365e2e8`, 6 A,B,B,A rounds | [atlas-1193-unbounded-summary.md](../synthetic/records/step4-baseline-b6365e2e8/atlas-1193-unbounded-summary.md), [atlas-1193-spilled-summary.md](../synthetic/records/step4-baseline-b6365e2e8/atlas-1193-spilled-summary.md) |
| External sort and item 1754 three-pair isolating bisect (unbounded) | `atlas` (Intel Core i5-13500, kernel `7.3.3`, CPU 2/3 pinned, 1 thread) | Sparkles `55cfccef0` -> `b802e9941` -> `3d6b3da29` -> `b6365e2e8`, 4 A,B,B,A rounds | [atlas-bisect-1-batch20b-summary.md](../synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-1-batch20b-summary.md), [atlas-bisect-2-batch20a-1193-summary.md](../synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-2-batch20a-1193-summary.md), [atlas-bisect-3-post-20a-summary.md](../synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-3-post-20a-summary.md) |
| External sort isolated elapsed-time A/B (`distinct-join`, `order-by-full`) | `atlas` (Intel Core i5-13500, kernel `7.3.3`, user busy loops, 0.00% steal) | Sparkles `b802e9941` vs `3d6b3da29`, 4 A,B,B,A rounds, 20 timed requests | [atlas-1193-elapsed-summary.md](../synthetic/records/step4-baseline-b6365e2e8/atlas-1193-elapsed-summary.md), [atlas-1193-elapsed-samples.tsv](../synthetic/records/step4-baseline-b6365e2e8/atlas-1193-elapsed-samples.tsv), [atlas-1193-elapsed-binaries.sha256](../synthetic/records/step4-baseline-b6365e2e8/atlas-1193-elapsed-binaries.sha256) |

<!-- Immutable run records link to these historical fragments. -->

Archived analysis · <a id="charged-distinct-buffers"></a>[Memory used by DISTINCT](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/memory/RESULTS.md#charged-distinct-buffers)
