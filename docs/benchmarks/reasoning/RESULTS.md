---
description: OWL 2 QL query answers and OWL 2 RL materialization on LUBM and OWL2Bench.
---

# LUBM and reasoning results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

LUBM (Lehigh University Benchmark) and OWL2Bench test reasoning over synthetic university graphs, while NPD tests query rewriting over oil-and-gas schemas. All five engines returned the same answers to 14 queries over the materialized
LUBM graph. The separate [Nemo comparison](#against-nemo) measures materialization
time and memory on LUBM and OWL2Bench.

## OWL 2 QL query answers

Quiet `forge` cold-process wall runs (4 Rayon threads, 12 GiB memory cap, 60 s query timeout,
`ontop.existentialReasoning=true`) compare Sparkles' OWL 2 QL rewriter against Ontop 5.5.0
over H2 on LUBM, NPD and OWL2Bench at one and five universities. Headline speedups cover
only the queries with exact bag agreement in each suite.

| Suite | Exact bag agreement | Queries timed | Sparkles total (s) | Ontop total (s) | Sparkles median (ms) | Ontop median (ms) | Geomean speedup |
|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM | 14 / 14 | 14 | **0.90** | 30.17 | **64.4** | 2,119.0 | 33.44× |
| NPD (exact bag match) | 26 / 31 | 26 | **1.72** | 119.43 | **64.2** | 4,598.6 | **69.91×** |
| OWL2Bench(1) (excl. `q20`) | 9 / 10 | 9 | **0.58** | 22.73 | **64.4** | 2,519.9 | 39.21× |
| OWL2Bench(5) (excl. `q20`) | 9 / 10 | 9 | **1.03** | 21.33 | **114.6** | 2,118.7 | 20.46× |

On NPD, `npd.ql-record.json` establishes exact bag agreement on 26 of 31 queries with a 69.91×
geomean speedup against the retained Ontop 5.5.0 baseline. Four additional queries (`q15`,
`q17`, `q18` and `q19`) return identical row counts (892, 36, 76 and 7) with different result
bags in the record, and `q12` returns 70 rows in Sparkles (64.9 ms) versus 69,664 rows in
Ontop 5.5.0 (47.46 s).
On OWL2Bench `q20`, Sparkles QL rewriting returns extra reflexive self-pairs under
`hasSameHomeTownWith` (6,490 vs 2,825 rows at one university and 41,079 vs 17,904 rows at
five universities), so `q20` is excluded from both OWL2Bench geomeans. Sparkles also passes
the four applicable [W3C entailment tests](../../specs/F17-query-time-reasoning.md#owl-2-ql-rewriting).

The immutable `forge` records are [lubm.ql-record.json](runs/2026-12-28-forge-27b2cd3/lubm.ql-record.json),
[npd.ql-record.json](runs/2026-12-28-forge-27b2cd3/npd.ql-record.json),
[owl2bench-1.ql-record.json](runs/2026-12-28-forge-27b2cd3/owl2bench-1.ql-record.json) and
[owl2bench-5.ql-record.json](runs/2026-12-28-forge-27b2cd3/owl2bench-5.ql-record.json).

## LUBM and reasoning

### LUBM(100)

UBA 1.7 generates 13,876,262 base triples. On `27b2cd3` (10 threads), Sparkles materializes
the OWL 2 RL closure (10,907,379 derived triples) in 23.7 s at 1,603 MiB peak RSS (RDFS
derives 5,527,675 in 16.5 s at 1,140 MiB peak RSS). Every engine loads the same
24.3M-triple closure and runs queries under the [reference setup](../reference/README.md#setup).
All five engines agree on all 14 queries. See [Run environment](#run-environment).

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| q1 | **3.6 ± 0.2** | 7.5 ± 0.8 | 7.0 ± 0.7 | **3.6 ± 0.2** | 959.2 ± 7.0 |
| q2 | **17.3 ± 0.1** | 1274.3 ± 27.3 | 60.6 ± 6.9 | 2856.2 ± 25.9 | 4295.6 ± 19.5 |
| q3 | **3.6 ± 0.2** | 6.9 ± 0.5 | 8.4 ± 1.0 | 3.7 ± 0.2 | 2388.5 ± 28.5 |
| q4 | **3.7 ± 0.3** | 7.4 ± 0.3 | 11.7 ± 1.3 | 4.0 ± 0.1 | 286.4 ± 20.1 |
| q5 | **3.9 ± 0.3** | 8.5 ± 0.5 | 7.5 ± 0.5 | 6.8 ± 0.2 | 3166.5 ± 17.2 |
| q6 | **36.4 ± 5.2** | 944.7 ± 56.6 | 647.1 ± 4.0 | 407.6 ± 9.7 | 1701.9 ± 11.3 |
| q7 | **3.8 ± 0.3** | 6.6 ± 0.4 | 11.9 ± 0.7 | 3.9 ± 0.1 | 4.8 ± 0.2 |
| q8 | **10.7 ± 8.2** | 67.9 ± 18.3 | 153.5 ± 7.2 | 33.3 ± 1.1 | 9527.7 ± 33.4 |
| q9 | 461.4 ± 5.3 | 4446.1 ± 82.9 | **221.6 ± 9.2** | 7273.9 ± 50.2 | 17660.2 ± 29.5 |
| q10 | **3.5 ± 0.2** | 6.0 ± 0.6 | 6.7 ± 0.2 | 4.3 ± 1.4 | 2975.5 ± 14.7 |
| q11 | **3.7 ± 0.1** | 7.4 ± 0.5 | 5.5 ± 0.3 | 4.6 ± 0.2 | 147.4 ± 6.2 |
| q12 | **3.7 ± 0.2** | 7.9 ± 0.4 | 7.8 ± 0.5 | 5.9 ± 0.2 | 30.5 ± 1.9 |
| q13 | **4.0 ± 0.2** | 8.4 ± 0.5 | 11.3 ± 0.6 | 5.9 ± 0.2 | 7.1 ± 1.2 |
| q14 | **28.2 ± 0.3** | 561.3 ± 64.9 | 494.5 ± 4.8 | 328.6 ± 12.2 | 1370.7 ± 29.2 |

Cold times are medians over three restarts. Closure load
times appear in [Bulk loading](../loading/RESULTS.md#bulk-loading) (Sparkles 226 MiB index,
5,144 MiB peak load RSS vs QLever's 1,778 MiB and TDB2's 6,299 MiB).

### Materialization at scale

Development measurements on a 32 GiB Namespace instance (28 GiB cgroup, no swap, 16
threads, `--max-inferred 0`, [study](../../specs/F16-materialization-at-scale.md#outcome)):

| Run | Time | Peak RSS | Derived triples |
|---|---:|---:|---:|
| LUBM(100), `rdfs` | 8.6 s | 3,125 MiB | |
| LUBM(1000), `rdfs`, 138,278,680 input triples | 90.9 s | 15,187 MiB | 55,069,413 |

### OWL2Bench

The scale test on build `29f54c39` completed through five universities.
The [Nemo comparison](#against-nemo) checks the derived graph at one university and the derived count at five.
Closure operators evaluate transitive and equivalence rules
([design](../../specs/F23-reasoner-core/SPEC.md#closure-operators)). Ranges cover three
interleaved Forge rounds (20 threads, 14 GiB cap, no swap, including writing the inferred
graph).

| Run | Operators | Operators, peak RSS | Derived triples |
|---|---:|---:|---:|
| OWL2Bench, 1 university, `owl-rl` | 1.31 to 1.39 s | 675 to 709 MiB | 1,400,688 |
| OWL2Bench, 2 universities, `owl-rl` | 5.01 to 5.34 s | 1,296 to 1,396 MiB | 4,915,635 |
| OWL2Bench, 5 universities, `owl-rl` | 43.8 to 44.9 s | 9.0 to 9.5 GiB | 52,966,139 |
| OWL2Bench, 10 universities, `owl-rl` | killed at 14 GiB after 15 s | | |
| LUBM(100), `owl-rl` | 15.5 to 15.6 s | 4,158 to 4,184 MiB | 10,907,379 |
| LUBM(100), `rdfs` | 11.8 to 12.1 s | 3,083 to 3,120 MiB | |

Without closure operators, OWL2Bench(5) exhausted the 14 GiB cap after 13 min 38 s.
OWL2Bench(10) also exhausted a 28 GiB limit on Wally. A [separate Atlas
stress test](runs/2026-12-12-owl-profiles-atlas/record.json) on `549ea752`
reached the 180-second inference limit at 20 universities.

### Query-time closure operators on OWL2Bench

Medians of three Forge rounds running `sparkles query --reasoning demand --profile owl-rl --max-derived 0`
on unmaterialized OWL2Bench(1) (identical answers across rounds):

| Query | Operators | Operators, peak RSS | Rows |
|---|---:|---:|---:|
| q2 | 8.33 s | 1,222 MiB | 7,422 |
| q7 | 8.39 s | 1,226 MiB | 1,685 |
| q12 | 8.50 s | 1,203 MiB | 2,495 |
| q19 | 8.53 s | 1,236 MiB | 859 |

### Sampled rule-body planning

Interleaved Atlas rounds of `examples/lubm.rs` compare greedy vs sampled rule-body join
ordering with identical derived-fact digests.

| Workload | Threads | Greedy orders | Sampled orders | Pairs |
|---|---|---|---|---|
| OWL2Bench(5), rules | 1 | 51.6 to 51.8 s | **29.9 s** | 3 |
| OWL2Bench(5), rules | 20 | 12.5 to 12.8 s | **9.5 to 9.7 s** | 5 |
| OWL2Bench(5), materialization | 1 | 102.5 to 102.8 s | **80.6 to 80.8 s** | 2 |
| OWL2Bench(5), materialization | 20 | 45.5 to 49.2 s | **42.5 to 42.7 s** | 3 |
| OWL2Bench(1), rules | 1 | 976 to 988 ms | **662 to 696 ms** | 7 |
| OWL2Bench(1), rules | 20 | 403 to 451 ms | **319 to 355 ms** | 7 |
| LUBM(100), rules | 1 | 14.50 to 14.55 s | 14.51 to 14.55 s | 6 |
| LUBM(100), rules | 20 | 2.85 to 2.91 s | 2.82 to 2.89 s | 6 |
| LUBM(100), materialization | 1 | 40.7 to 41.3 s | 40.7 to 40.8 s | 3 |
| LUBM(100), materialization | 20 | 18.4 to 18.8 s | 18.5 to 18.7 s | 3 |
| LUBM(10), rules | 1 | 926 to 933 ms | 930 to 970 ms | 7 |
| LUBM(10), rules | 20 | 236 to 291 ms | 213 to 317 ms | 7 |
| LUBM(100), long-body user rules | 1 | 5.69 to 5.74 s | 5.68 to 5.70 s | 4 |
| LUBM(100), long-body user rules | 20 | 1.08 to 1.11 s | 1.08 to 1.14 s | 5 |
| LUBM(10), long-body user rules | 1 | 375 to 383 ms | 376 to 417 ms | 7 |
| LUBM(10), long-body user rules | 20 | 147 to 169 ms | 152 to 176 ms | 7 |

Sampled orders triggered on OWL2Bench (`prp-key`) and added 4 ms median planning overhead
on LUBM(10) at 1 thread, with peak heap within 3.1 MiB under OWL 2 RL. These Atlas runs
have not been repeated on Forge.

### Small incremental runs

Medians of six Forge rounds (16 threads) applying, undoing and reapplying a 1,000-triple
edit against a kept closure on 13.1M LUBM-style triples (`examples/lubm.rs`):

| Run, 16 threads | Change | Undo | Change again | Full run | Kept closure |
|---|---:|---:|---:|---:|---:|
| RDFS | 18 ms | 13.5 ms | 12 ms | 14.7 s | 927 MiB |
| OWL 2 RL | 40.5 ms | 44.5 ms | 25 ms | 20.8 s | 1,244 MiB |

Omitting explicit facts from the kept closure cuts its memory to 41–47% of full retention.

Repeated multi-size edits (`churn`, three Atlas rounds per configuration, not rerun on
Forge, [details](../../specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18)):

| Run | Change | Undo | Change again | Second undo |
|---|---:|---:|---:|---:|
| RDFS, 100 triples, 1 thread | 8.0 ms | 2.7 ms | 2.3 ms | 2.1 ms |
| RDFS, 1,000 triples, 1 thread | 19.4 ms | 14.0 ms | 12.7 ms | 11.7 ms |
| RDFS, 10,000 triples, 1 thread | 130 ms | 127 ms | 106 ms | 105 ms |
| OWL 2 RL, 100 triples, 1 thread | 12.0 ms | 10.7 ms | 6.2 ms | 8.7 ms |
| OWL 2 RL, 1,000 triples, 1 thread | 48.6 ms | 83.3 ms | 37.2 ms | 69.3 ms |
| OWL 2 RL, 10,000 triples, 1 thread | 379 ms | 957 ms | 366 ms | 823 ms |
| RDFS, 100 triples, pool of 16 | 5.5 ms | 2.8 ms | 2.1 ms | 2.1 ms |
| RDFS, 1,000 triples, pool of 16 | 11.4 ms | 10.6 ms | 9.5 ms | 9.9 ms |
| RDFS, 10,000 triples, pool of 16 | 79.3 ms | 88.0 ms | 77.4 ms | 78.0 ms |
| OWL 2 RL, 100 triples, pool of 16 | 8.8 ms | 11.3 ms | 5.8 ms | 10.2 ms |
| OWL 2 RL, 1,000 triples, pool of 16 | 27.2 ms | 53.4 ms | 24.3 ms | 48.4 ms |
| OWL 2 RL, 10,000 triples, pool of 16 | 210 ms | 411 ms | 200 ms | 367 ms |

Tail-only column joins on wide n-ary relations fall back to relation scans (30× slower on
a 5-ary relation's second column, vs 0.6× on binary object joins).

### The rule plug-in against the reasoner's maintenance

Shared-laptop medians comparing Sparkles' native kept-closure reasoner against `RuleProgram`
on the incremental fixed-point operator for RDFS edits (identical closures after every
step, approximate due to shared host):

| Data | Change, reasoner | Change, operator | Undo, reasoner | Undo, operator |
|---|---:|---:|---:|---:|
| LUBM(1), 100 triples, 6 rounds | **31.8 ms** | 133 ms | **23.0 ms** | 347 ms |
| LUBM(1), 1,000 triples, 6 rounds | **11.3 ms** | 677 ms | **14.4 ms** | 1,526 ms |
| LUBM(10), 100 triples, 10 rounds | **4.7 ms** | 705 ms | **4.6 ms** | 1,325 ms |
| LUBM(10), 1,000 triples, 10 rounds | **10.9 ms** | 7,136 ms | **9.6 ms** | 15,063 ms |

The generic operator holds explicit facts alongside derived facts (~1,000 B vs 57–82 B per
derived fact) and runs 4–1,600× slower, so reasoner maintenance stays on its dedicated
derived tier.

### Reasoner witnesses

Sparkles derived 1,400,688 triples on OWL2Bench(1) with the default settings.
Saving up to eight explanations per fact exhausted the 11 GB address space on
build `25f927df`. Reasoner witnesses are off by default
([settings](../../specs/F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416)).
The table shows a single eight-thread run on Namespace.

| Run, bound 8 | Run | Witnesses | Facts | Truncated | Kept witnesses | Witness heap | Peak heap |
|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM, 1 university, `rdfs` | 1.2 s | 1.1 s | 74,203 | 28,429 | 246,063 | 58 MiB | 238 MiB |
| LUBM, 1 university, `owl-rl` | 5.2 s | 5.0 s | 132,492 | 89,285 | 729,859 | 190 MiB | 458 MiB |
| LUBM, 10 universities, `rdfs` | 15.9 s | 13.5 s | 677,738 | 248,201 | 2,139,973 | 574 MiB | 1,416 MiB |
| LUBM, 10 universities, `owl-rl` | 51.1 s | 48.8 s | 1,233,449 | 828,320 | 6,763,141 | 1,753 MiB | 3,286 MiB |
| OWL2Bench, 1 university, `owl-rl` | ran out of memory | | | | | | |

Incremental 1,000-triple `rdfs` edits on LUBM(10):

| Run, `rdfs` | Without witnesses | With witnesses, bound 8 |
|---|---:|---:|
| Full run | **1.5 s** | 14.6 s |
| Settle after reading the closure back | **0.23 s** | 12.0 s |
| Change | **12 ms** | 5.3 s |
| Undo | **10 ms** | 4.5 s |
| Change again | **8 ms** | 6.6 s |
| Kept closure | **83 MiB** | 849 MiB |

Witnesses are not persisted, so reopening rebuilds them, and edits re-evaluate truncated
facts (~230k on LUBM(10)).

### OWL 2 RL reference agreement

Sparkles matched the aligned rule set triple for triple. The W3C subset
omits Sparkles vocabulary extensions, so its closure is smaller. The last
column counts facts in that subset that Sparkles missed.

The comparison used [Nemo 0.10.1](README.md#the-owl-2-rl-reference)
across LUBM(1), OWL2Bench(1) and 66 of 70 W3C OWL 2 RL test cases (those with RDF/XML
premises and no imports).

| Input | Base triples | Derived by Sparkles | Aligned difference | Derived by the W3C program | Missing from Sparkles |
|---|---:|---:|---:|---:|---:|
| LUBM(1) | 100,836 | 85,098 | 0 | 67,268 | 0 |
| OWL2Bench(1) | 54,815 | 1,400,688 | 0 | 1,395,689 | 0 |
| 66 W3C OWL 2 RL test cases | | 28,004 | 0 | 3,946 | 0 |

Incremental 1% insertions and deletions on LUBM(1) and OWL2Bench(1) also matched Nemo
exactly. On OWL2Bench(1), deleting into the ~1,100-person `hasSameHomeTownWith` clique
exceeds the incremental bound and falls back to full materialization.

### Against Nemo

The table reports median wall time and the highest peak RSS over three rounds.
Sparkles starts from a loaded store and writes the derived graph. Single-threaded
Nemo 0.10.1 imports encoded N-Triples, evaluates the rules and exports the results.
The reasoning column isolates rule evaluation. The paired runs matched the
[aligned Nemo program](README.md#the-owl-2-rl-reference) triple for triple.

The reference host ran Sparkles `27b2cd3` on LUBM(10) and OWL2Bench(1) and
`c02d0ffd8` on LUBM(100). The Nemo baselines for these three workloads come
from the paired runs with `c02d0ffd8`.

| Input | Host | Profile | Derived triples | Nemo | Nemo reasoning | Sparkles, 1 thread | Sparkles, 20 threads | Peak RSS, Nemo and Sparkles at 20 threads | Incremental 1% ins / del |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM(10) | Reference i5-13500 | `owl-rl` | 1,038,100 | 27.28 s | 18.66 s | 2.50 s | **1.84 s** | **437** and 529 MiB | 0.34 / 0.47 s |
| OWL2Bench(1) | Reference i5-13500 | `owl-rl` | 1,400,688 | 19.59 s | 17.39 s | 0.96 s | **0.92 s** | **132** and 327 MiB | 0.76 / 1.89 s |
| LUBM(100) | Reference i5-13500 | `owl-rl` | 10,907,379 | 305.34 s | 204.41 s | 33.13 s | **21.08 s** | 4,235 and **3,085** MiB | — |
| OWL2Bench(5) | Reference i5-13500 | `owl-rl` | 52,966,139 | — | — | 29.89 s | 30.33 s | 2,933 (archived) and **671** MiB | — |
| LUBM(10) | Second i5-13500 | `rdfs` | 526,316 | 8.33 s | 3.60 s | 2.55 s | **2.31 s** | **229** and 812 MiB | — |
| LUBM(100) | Second i5-13500 | `rdfs` | 5,527,675 | 93.0 s | 38.8 s | 19.5 s | **15.0 s** | **2,234** and 2,861 MiB | — |
| OWL2Bench(1) | Second i5-13500 | `rdfs` | 23,335 | 0.48 s | 0.19 s | **0.11 s** | 0.12 s | **22** and 221 MiB | — |
| OWL2Bench(5) | Second i5-13500 | `rdfs` | 148,189 | 2.83 s | 1.12 s | 0.54 s | **0.47 s** | **75** and 560 MiB | — |

On OWL2Bench(5), [Sparkles `ee173710`](runs/sha256-6ac4e5ea672b318c44b159c64742e6515f910d28bc9d7d424a4c609817c5e27b/owl2bench-5.rl-reference.json) derived
52,966,139 triples in each of six runs from 349,607 base triples. Peak RSS was
583 MiB at one thread and 671 MiB at 20 threads under a 13 GiB cap with swap disabled.
The archived Nemo 0.10.1 run (`owl2bench-5-owl-rl.json`) peaked at 2,933 MiB
on a separate Intel Core i5-13500 host. The confirmation checked the archived
count only. The table omits Nemo timings for this input because the hosts differ.

On the reference host, Sparkles finishes LUBM(100) `owl-rl` 14.5× faster than Nemo total wall time and
9.7× faster than Nemo's reasoning step alone, while using 27% less peak RAM at 3,085 MiB
versus 4,235 MiB (3,045 MiB at 1 thread). At 1 thread on `27b2cd3`, LUBM(10) peaks at
338 MiB (below Nemo's 437 MiB) and OWL2Bench(1) peaks at 228 MiB. Nemo uses less peak
memory on these two inputs at 20 Sparkles threads and on all four RDFS inputs.

The immutable `forge` records are [lubm-10.rl-reference.json](runs/2026-12-28-forge-27b2cd3/lubm-10.rl-reference.json),
[owl2bench-1.rl-reference.json](runs/2026-12-28-forge-27b2cd3/owl2bench-1.rl-reference.json) and
[lubm-100.rl-reference.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-100.rl-reference.json).

### Memory of the commit

The table compares `sparkles infer --full` under `owl-rl` before and after the memory work
of roadmap item 845. Both builds ran in alternation on `atlas` under a 9 GiB cap. Other
work shared the host, so the times are approximate, and the published comparison above
stays on its quiet builds.

| Input | Threads | Rounds | Peak RSS before | Peak RSS after | Time before | Time after |
|---|---:|---:|---:|---:|---:|---:|
| OWL2Bench(1) | 1 | 3 | 266–280 MiB | 205–206 MiB | 21.7–23.8 s | 2.0–2.3 s |
| OWL2Bench(1) | 20 | 3 | 303–323 MiB | 219–223 MiB | 21.6–22.0 s | 2.0–2.2 s |
| OWL2Bench(5) | 1 | 2 | 2,018–2,028 MiB | 342–344 MiB | 819–874 s | 68 s |
| OWL2Bench(5) | 20 | 2 | 2,049–2,103 MiB | 429–430 MiB | 798–821 s | 70 s |

The build before spent most of its time on a check of the free disk space at every step of
a key's decoding, which is a defect newer than the published build. The times therefore
show its repair and no gain over the published times.

The [reference harness](README.md#the-owl-2-rl-reference) then compared the new build with
Nemo 0.10.1 on the same host and cap, in rounds of its own. Both closures were equal triple
for triple.

| Input | Rounds | Nemo | Sparkles, 1 thread | Sparkles, 20 threads | Peak RSS, Nemo | Peak RSS, 1 thread | Peak RSS, 20 threads |
|---|---:|---:|---:|---:|---:|---:|---:|
| OWL2Bench(1) | 3 | 19.95 s | 2.27 s | 2.37 s | **129 MiB** | 185 MiB | 199 MiB |
| OWL2Bench(5) | 1 | 1,014.9 s | 91.4 s | 70.9 s | 2,911 MiB | **317 MiB** | 408 MiB |

The records are [before-after.json](runs/2026-12-26-item-845-atlas/before-after.json),
[owl2bench-1.rl-reference.json](runs/2026-12-26-item-845-atlas/owl2bench-1.rl-reference.json)
and [owl2bench-5.rl-reference.json](runs/2026-12-26-item-845-atlas/owl2bench-5.rl-reference.json).

## Directed closure

The [single-cycle experiment](README.md#directed-closure) compared `12113680c`
as A with `019b66b63` as B on quiet `forge`. The time columns give each arm’s
median over all 32 invocations, including warm-ups. The B/A column and 95%
interval use only the 30 measured pairs. Counts and digests matched throughout
the [128-vertex](records/closure-1753/n-128.jsonl) and
[1,024-vertex](records/closure-1753/n-1024.jsonl) runs.

| Vertices | Shape | A in ms | B in ms | Median B/A | 95% interval |
|---:|---|---:|---:|---:|---|
| 128 | Cycle | 3.529 | 3.748 | 1.0111 | 0.9823–1.0509 |
| 128 | Chord | 3.472 | 3.600 | 1.0008 | 0.9629–1.0669 |
| 128 | Chain | 2.240 | 2.274 | 1.0154 | 0.9829–1.0430 |
| 128 | Mixed | 2.451 | 2.478 | 0.9885 | 0.9741–1.0373 |
| 1,024 | Cycle | **89.590** | 91.530 | 1.0261 | 1.0023–1.0456 |
| 1,024 | Chord | **90.259** | 91.338 | 1.0111 | 1.0002–1.0258 |
| 1,024 | Chain | 46.559 | **45.400** | **0.9733** | 0.9524–0.9884 |
| 1,024 | Mixed | 51.377 | 51.233 | 1.0001 | 0.9790–1.0293 |

The shortcut slowed its target cycle by 2.6% at 1,024 vertices. Finding one
component takes little work compared with emitting 1,047,552 derived facts.
The larger chain ran faster, but the shortcut applies only to cycles.

A second quiet-`forge` comparison paired `0a5ce3938` as A against `d359588bd`
as B using the same driver, 2 warm-up pairs, 30 alternating AB and BA pairs
and 10,000 bootstrap resamples with seed 1753. Counts and digests matched with
zero answer mismatches across the
[128-vertex](records/closure-1753-d359588bd/n-128.jsonl) and
[1,024-vertex](records/closure-1753-d359588bd/n-1024.jsonl) runs, identified by
the [source hashes](records/closure-1753-d359588bd/sources.txt) and
[CPU record](records/closure-1753-d359588bd/cpu.txt).

| Vertices | Shape | A in ms | B in ms | Median B/A | 95% interval |
|---:|---|---:|---:|---:|---|
| 128 | Cycle | 3.755 | 3.708 | 0.9939 | 0.9167–1.0310 |
| 128 | Chord | 3.768 | 3.792 | 0.9887 | 0.9464–1.0552 |
| 128 | Chain | 2.388 | **2.220** | **0.9319** | 0.9121–0.9460 |
| 128 | Mixed | 2.508 | **2.445** | **0.9729** | 0.9613–0.9990 |
| 1,024 | Cycle | 95.429 | 96.637 | 1.0209 | 0.9988–1.0380 |
| 1,024 | Chord | 95.309 | 97.004 | 1.0143 | 0.9954–1.0317 |
| 1,024 | Chain | 49.809 | **45.449** | **0.9188** | 0.9001–0.9336 |
| 1,024 | Mixed | 52.431 | 51.231 | 0.9816 | 0.9587–1.0098 |

Every `cycle` and `chord` 95% interval spans `1.0`, which is noise under the
Intel comparison rule. Meanwhile `d359588bd` is 6.8% to 8.1% faster on `chain`
and 2.7% faster on `mixed` at 128 vertices. The unverified 9.3% slowdown did
not reproduce on quiet `forge`.

## Derived-table cache calibration

Allocator calibration confirms the cache estimate equals live requested heap plus 16 B per
allocation ([methodology](README.md#derived-table-cache-calibration)):

| Cache shape | Live requested heap | Allocations | Calibrated estimate |
|---|--:|--:|--:|
| Empty table with long cache-key strings | 2,120 B | 5 | 2,200 B |
| Spare fact-vector and local-key capacity | 58,231 B | 26 | 58,647 B |
| Hash-table growth across 64 entries | 28,848 B | 387 | 35,040 B |
| Shared chunks across three progressive session tables | 43,041 B | 21 | 43,377 B |
| One shared table across five cache keys | 13,272 B | 19 | 13,576 B |

On Boat, the LUBM(1) diagnostic matched all 14 materialized answers (80 tables, 8.14 MB
estimated, no eviction). On Atlas (48 trials), shrinking 1,024 to 768 borrowed entries
under three readers took 239 µs median (244 µs slowest lookup, zero misses).

## Query-time reasoning latency

This [rewrite gate](../../BENCHMARKING.md#derivation-on-demand-and-rdfs-on-read) baseline
times 14 queries on 10 LUBM-style universities (~1.3M triples, 12 threads, Forge, median
of 15 runs across 5 rotated rounds, excluding equality fixtures). Every mode matched the
materialized answers.

| Query | rdfs materialized | rdfs demand | rdfs demand, cached | RDFS on read | owl-rl materialized | owl-rl demand | owl-rl demand, cached |
|---|--:|--:|--:|--:|--:|--:|--:|
| q1 | 0.064 | 42.6 | 0.331 | 0.380 | 0.042 | 2,017 | 1,517 |
| q2 | 0.633 | 49.5 | 3.87 | 14.4 | 3.01 | 2,212 | 2,989 |
| q3 | 0.060 | 43.7 | 0.394 | 2.50 | 0.053 | 1,995 | 1,535 |
| q4 | 0.164 | 44.1 | 1.35 | 0.653 | 0.139 | 2,060 | 2,549 |
| q5 | 0.142 | 48.6 | 1.42 | 9.09 | 0.130 | 2,058 | 1,556 |
| q6 | 0.915 | 106 | 51.5 | 1.63 | 1.19 | 2,344 | 1,204 |
| q7 | 0.116 | 44.3 | 0.644 | 2.63 | 0.093 | 2,012 | 2,173 |
| q8 | 2.67 | 127 | 76.9 | 12.2 | 2.96 | 2,043 | 2,599 |
| q9 | 7.84 | 96.4 | 49.6 | 7.28 | 8.60 | 2,565 | 2,986 |
| q10 | 0.063 | 42.1 | 0.424 | 1.70 | 0.058 | 2,029 | 1,537 |
| q11 | 0.061 | 43.3 | 0.360 | 0.109 | 0.098 | 2,005 | 1,544 |
| q12 | 0.059 | 43.6 | 0.740 | 0.167 | 0.168 | 2,049 | 2,247 |
| q13 | 0.039 | 41.1 | 0.300 | 0.109 | 0.081 | 2,025 | 1,549 |
| q14 | 0.929 | 41.6 | 0.456 | 1.34 | 0.905 | 2,244 | 1,203 |

Under `owl-rl`, every on-demand query takes ~2 s (even `q1`, which needs no inference),
and caching does not help because the 256 MiB table cache thrashes (~85 misses per round).

### Reuse of tables across commits

On quiet Atlas (20 threads, 10 LUBM-style universities, mean of two five-round medians),
`owl-rl` `reasoning=demand` reuses schema and anchor tables after an unrelated commit and
recomputes all tables after a relevant commit (all answers verified against uncached reads):

| Query | unrelated, reuse | tables read | relevant, reuse |
|---|--:|--:|--:|
| q1 | 64.9 | 2 of 10 | 225 |
| q2 | 146 | 6 of 30 | 386 |
| q3 | 2.63 | 2 of 10 | 248 |
| q4 | 10.5 | 5 of 25 | 258 |
| q5 | 52.8 | 2 of 10 | 321 |
| q6 | 1,785 | 1 of 5 | 2,199 |
| q7 | 9.71 | 4 of 20 | 226 |
| q8 | 731 | 9 of 25 | 2,327 |
| q9 | 755 | 6 of 30 | 1,038 |
| q10 | 6.07 | 6 of 10 | 234 |
| q11 | 2.23 | 6 of 10 | 257 |
| q12 | 87.7 | 12 of 20 | 343 |
| q13 | 25.2 | 2 of 10 | 260 |
| q14 | 0.63 | 5 of 5 | 236 |

Anchor lookup adds ~8 µs per session, while `rdfs` never reuses tables because `rdfs4`
reads every fact.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| OWL2Bench(5) full OWL 2 RL materialization | Reference Intel Core i5-13500, 13 GiB cap, no swap | Sparkles `ee173710bbbbc4c14e7d57abe5747ac32c837cd0` | [Six timed runs](runs/sha256-6ac4e5ea672b318c44b159c64742e6515f910d28bc9d7d424a4c609817c5e27b/owl2bench-5.rl-reference.json) |
| LUBM(100), RL (`lubm-10`, `owl2bench-1`) and QL (`lubm`, `npd`, `owl2bench-1`, `owl2bench-5`) Sparkles refresh | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`), Ontop 5.5.0 | [lubm-100-record.json](runs/2026-12-28-forge-27b2cd3/lubm-100-record.json), [lubm-10.rl-reference.json](runs/2026-12-28-forge-27b2cd3/lubm-10.rl-reference.json), [owl2bench-1.rl-reference.json](runs/2026-12-28-forge-27b2cd3/owl2bench-1.rl-reference.json), [lubm.ql-record.json](runs/2026-12-28-forge-27b2cd3/lubm.ql-record.json), [npd.ql-record.json](runs/2026-12-28-forge-27b2cd3/npd.ql-record.json), [owl2bench-1.ql-record.json](runs/2026-12-28-forge-27b2cd3/owl2bench-1.ql-record.json), [owl2bench-5.ql-record.json](runs/2026-12-28-forge-27b2cd3/owl2bench-5.ql-record.json) |
| OWL 2 RL against Nemo 0.10.1 (quiet `forge` baseline) | `forge` (Intel Core i5-13500, 20 CPUs, 15.6 GiB RAM) | Sparkles `c02d0ffd8fcfe3a9fdb00f532ad1609dec09f12b`, Nemo 0.10.1 | [lubm-10.rl-reference.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-10.rl-reference.json), [owl2bench-1.rl-reference.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-1.rl-reference.json), [lubm-100.rl-reference.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-100.rl-reference.json) |
| OWL 2 QL against Ontop 5.5.0 (quiet `forge`) | `forge` (Intel Core i5-13500, 4 Rayon threads, 12 GiB cap) | Sparkles `c131e42c3b8716e710c15d5b43ccfd9067136005`, Ontop 5.5.0 (H2 2.3.232) | [lubm.record.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm.record.json), [npd.record.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/npd.record.json), [owl2bench-1.record.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-1.record.json), [owl2bench-5.record.json](runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-5.record.json) |
| LUBM(100) full suite and materialization | `forge` | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-lubm-100-forge.json](../2026-10-23-lubm-100-forge.json) |
| LUBM(100) paired `q2` secondary probes | `forge` | Sparkles `187f3170`, 2026-10-25 | [2026-10-25-lubm-secondary-probes-forge.json](../2026-10-25-lubm-secondary-probes-forge.json) |
| Materialization at scale (LUBM(1000)) | Namespace (16 vCPU, 32 GiB, 28 GiB cgroup, no swap) | Sparkles `0e0fa5b4` | [Materialization study](../../specs/F16-materialization-at-scale.md#outcome) |
| OWL2Bench and closure operators | `forge` (20 threads, 14 GiB cgroup, no swap) | Operators `29f54c39`, 2026-11-01 | [2026-11-01-reasoning-closures-forge.json](../2026-11-01-reasoning-closures-forge.json) |
| Query-time closure operators on OWL2Bench(1) | `forge` | Operators `365cffcf`, 2026-11-20 | [env.txt](runs/2026-11-20-item-521-forge/env.txt), [gate.sh.txt](runs/2026-11-20-item-521-forge/gate.sh.txt), [gate.log.txt](runs/2026-11-20-item-521-forge/gate.log.txt), [owl2bench-summary.txt](runs/2026-11-20-item-521-forge/owl2bench-summary.txt) |
| Sampled rule-body planning | `atlas` (Intel Core i5-13500) | Sparkles `a63916c0`, 2026-11-14 | [run.sh.txt](runs/2026-11-14-item-939-atlas/run.sh.txt), [env.txt](runs/2026-11-14-item-939-atlas/env.txt), [long-bodies.rules](runs/2026-11-14-item-939-atlas/long-bodies.rules), [plan-counts.txt](runs/2026-11-14-item-939-atlas/plan-counts.txt), [results-part1.txt](runs/2026-11-14-item-939-atlas/results-part1.txt), [results-part2.txt](runs/2026-11-14-item-939-atlas/results-part2.txt), [summary.txt](runs/2026-11-14-item-939-atlas/summary.txt) |
| Small incremental runs (1,000 triples) | `forge` (16 threads) | Sparkles `77789822` (2026-10-23); format-2 kept-closure size `534a7ad3` | [Materialization measurements](../../specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18) |
| Incremental `churn` and fixed-point / relations maintenance | `atlas` (benchmark worker) | Sparkles `1590064b`, 2026-11-14 to 2026-11-16 | Churn · [run.sh.txt](runs/2026-11-14-item-113-atlas/run.sh.txt), [env.txt](runs/2026-11-14-item-113-atlas/env.txt), [results.txt](runs/2026-11-14-item-113-atlas/results.txt), [steps.txt](runs/2026-11-14-item-113-atlas/steps.txt); Fixed point · [run.sh.txt](runs/2026-11-14-item-837-atlas/run.sh.txt), [env.txt](runs/2026-11-14-item-837-atlas/env.txt), [results.txt](runs/2026-11-14-item-837-atlas/results.txt), [keep-938.txt](runs/2026-11-14-item-837-atlas/keep-938.txt); Relations · [run.sh.txt](runs/2026-11-15-item-839-atlas/run.sh.txt), [env.txt](runs/2026-11-15-item-839-atlas/env.txt), [results.txt](runs/2026-11-15-item-839-atlas/results.txt); Additional relation tests · [run.sh.txt](runs/2026-11-16-item-839-phase3-atlas/run.sh.txt), [env.txt](runs/2026-11-16-item-839-phase3-atlas/env.txt), [results.txt](runs/2026-11-16-item-839-phase3-atlas/results.txt) |
| Rule plug-in vs. reasoner maintenance | `stanley` (shared development laptop) | Sparkles `4a5bcac9`, 2026-11-14 | [run.sh.txt](runs/2026-11-14-item-547-stanley/run.sh.txt), [env.txt](runs/2026-11-14-item-547-stanley/env.txt), [l10-k1000.txt](runs/2026-11-14-item-547-stanley/l10-k1000.txt) |
| Reasoner witnesses | Namespace (8-core AMD EPYC, 16 GB) | Witnesses `25f927df`, 2026-11-01 | [run.sh.txt](runs/2026-11-01-witnesses-nsc/run.sh.txt), [env.txt](runs/2026-11-01-witnesses-nsc/env.txt), [mat.txt](runs/2026-11-01-witnesses-nsc/mat.txt), [latency-base.jsonl](runs/2026-11-01-witnesses-nsc/latency-base.jsonl), [latency-witnesses.jsonl](runs/2026-11-01-witnesses-nsc/latency-witnesses.jsonl) |
| OWL 2 RL reference agreement and deletion check | `stanley` (development laptop) | Sparkles `233f0362`, Nemo 0.10.1, 2026-11-09 | [commands.txt](runs/2026-11-09-rl-reference-agreement-stanley/commands.txt), [env.txt](runs/2026-11-09-rl-reference-agreement-stanley/env.txt), [deletion commands.txt](runs/2026-11-09-item-798-delete-stanley/commands.txt) |
| Materialization against Nemo 0.10.1 | `atlas` (benchmark worker) | Sparkles `faaddcdb`, harness `fcf8623a` (`acc3f8ad` for OWL2Bench(5) `owl-rl`), 2026-11-15 | [commands.txt](runs/2026-11-15-rl-reference-timing-atlas/commands.txt), [env.txt](runs/2026-11-15-rl-reference-timing-atlas/env.txt) |
| Derived-table cache calibration and resize | Boat worker `bx_4utxt2gu` (LUBM(1)) and `atlas` (Intel Core i5-13500, resize) | Calibration `9fb52238` and incremental caller-hold accounting | [record.json](runs/derived-table-cache-resize-atlas/record.json) |
| Query-time reasoning latency gate baseline | `forge` (12 Rayon threads) | Sparkles `53220ef6` (engine `04d49b57`), 2026-11-01 | [record.json](runs/2026-11-01-reasoning-latency-forge-53220ef6/record.json), [metrics.jsonl](runs/2026-11-01-reasoning-latency-forge-53220ef6/metrics.jsonl), [output.log](runs/2026-11-01-reasoning-latency-forge-53220ef6/output.log), [run.sh.txt](runs/2026-11-01-reasoning-latency-forge-53220ef6/run.sh.txt) |
| Reuse of tables across commits | `atlas` (20 Rayon threads, quiet) | Reuse `84dc3c11`, 2026-11-14 | [env.txt](runs/2026-11-14-item-19-table-reuse-atlas/env.txt) |
| Directed closure single-cycle experiment (quiet `forge`) | `forge` (1 thread, 2 GiB limit) | Sparkles `12113680c` vs `019b66b63` | [n-128.jsonl](records/closure-1753/n-128.jsonl), [n-1024.jsonl](records/closure-1753/n-1024.jsonl), [sources.txt](records/closure-1753/sources.txt) |
| Directed closure component verification (quiet `forge`) | `forge` (Intel Core i5-13500, 1 thread, 2 GiB limit) | Sparkles `0a5ce3938` vs `d359588bd` | [n-128.jsonl](records/closure-1753-d359588bd/n-128.jsonl), [n-1024.jsonl](records/closure-1753-d359588bd/n-1024.jsonl), [sources.txt](records/closure-1753-d359588bd/sources.txt), [cpu.txt](records/closure-1753-d359588bd/cpu.txt) |
