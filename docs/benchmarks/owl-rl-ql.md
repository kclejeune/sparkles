---
description: Published OWL 2 RL materialization results against Nemo and OWL 2 QL query-rewriting results against Ontop on the Intel Core i5-13500 reference host.
---

# OWL 2 RL and QL

OWL 2 RL and RDFS forward-chaining benchmarks run on LUBM and OWL2Bench, while OWL 2 QL query-rewriting benchmarks run on LUBM, NPD, and OWL2Bench. Reference runs use a quiet Intel Core i5-13500 host (20 logical CPUs, 15.6 GiB RAM).

Sparkles derives 52,966,139 triples on OWL2Bench(5) with peak RSS of 583 MiB at one thread and 671 MiB at 20 threads. The archived Nemo 0.10.1 run peaked at 2,933 MiB on a separate Intel Core i5-13500 host. On LUBM(100), 20-thread Sparkles finishes in 21.08 s against 305.34 s for single-threaded Nemo.

Sparkles answers verified QL queries faster than Ontop 5.5.0 on LUBM (14/14, 33.44× geomean) and NPD (26/31 exact bags, 69.91× geomean). The rankings exclude OWL2Bench `q20` because Sparkles returns extra reflexive rows.

[Comparison methods](reference/README.md) · [Full reasoning report](reasoning/RESULTS.md) · [Methodology](reasoning/README.md)

## OWL 2 RL materialization against Nemo 0.10.1

The table reports median wall time and the highest peak RSS over three rounds. Sparkles materializes the full closure from a loaded store. Single-threaded Nemo 0.10.1 uses aligned OWL 2 RL rules. Nemo's total time includes importing N-Triples and exporting derived facts, while `Nemo reasoning` isolates rule evaluation. The paired runs matched triple for triple. The separate OWL2Bench(5) confirmation checks the derived count against the archived Nemo closure.

| Workload | Host | Derived triples | Sparkles 20T (s) | Sparkles 1T (s) | Nemo total (s) | Nemo reasoning (s) | Speedup vs Nemo | Peak RSS, Nemo / Sparkles 20T | Incr. 1% ins / del (s) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| LUBM(10) | Reference i5-13500 | 1,038,100 | **1.84** | 2.50 | 27.28 | 18.66 | 14.8× | **437** / 529 MiB | 0.34 / 0.47 |
| OWL2Bench(1) | Reference i5-13500 | 1,400,688 | **0.92** | 0.96 | 19.59 | 17.39 | **21.3×** | **132** / 327 MiB | 0.76 / 1.89 |
| LUBM(100) | Reference i5-13500 | 10,907,379 | **21.08** | 33.13 | 305.34 | 204.41 | 14.5× | 4,235 / **3,085** MiB | — |
| OWL2Bench(5) | Reference i5-13500 | 52,966,139 | 30.33 | 29.89 | — | — | — | 2,933 (archived) / **671** MiB | — |

The [OWL2Bench(5) run record](reasoning/runs/sha256-6ac4e5ea672b318c44b159c64742e6515f910d28bc9d7d424a4c609817c5e27b/owl2bench-5.rl-reference.json) covers three rounds at each thread count under a 13 GiB cap. The table omits Nemo times and speedup for this input because the archived run used a different host.

Base triple counts are 1,272,868 for LUBM(10), 54,815 for OWL2Bench(1), 13,405,674 for LUBM(100), and 349,607 for OWL2Bench(5). At 1 thread, LUBM(10) peaks at 338 MiB (below Nemo's 437 MiB) and OWL2Bench(1) peaks at 228 MiB. On LUBM(100), Sparkles finishes 14.5× faster than Nemo total wall time and 9.7× faster than Nemo's reasoning phase alone, while using 27% less peak RAM at 3,085 MiB versus 4,235 MiB (3,045 MiB at 1 thread). Nemo uses less peak memory than 20-thread Sparkles on LUBM(10) and OWL2Bench(1).

The immutable run records are [lubm-10.rl-reference.json](reasoning/runs/2026-12-28-forge-27b2cd3/lubm-10.rl-reference.json), [owl2bench-1.rl-reference.json](reasoning/runs/2026-12-28-forge-27b2cd3/owl2bench-1.rl-reference.json), and [lubm-100.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-100.rl-reference.json).

## OWL 2 QL query answering against Ontop 5.5.0

Cold-process wall timings on the reference host (4 Rayon threads, 12 GiB memory limit, 60 s query timeout, `ontop.existentialReasoning=true`) compare Sparkles' OWL 2 QL rewriter against Ontop 5.5.0 over H2 across LUBM, NPD, OWL2Bench(1), and paired OWL2Bench(5). Ontop baselines for LUBM, NPD, and OWL2Bench(1) are retained from an earlier run on the same host. Headline speedups cover only queries with exact bag agreement in each suite.

| Suite | Exact bag agreement | Queries timed | Sparkles total (s) | Ontop total (s) | Sparkles median (ms) | Ontop median (ms) | Geomean speedup |
|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM | 14 / 14 | 14 | **0.90** | 30.17 | **64.4** | 2,119.0 | 33.44× |
| NPD (exact bag match) | 26 / 31 | 26 | **1.72** | 119.43 | **64.2** | 4,598.6 | **69.91×** |
| OWL2Bench(1) (excl. `q20`) | 9 / 10 | 9 | **0.58** | 22.73 | **64.4** | 2,519.9 | 39.21× |
| OWL2Bench(5) (excl. `q20`) | 9 / 10 | 9 | **1.03** | 21.33 | **114.6** | 2,118.7 | 20.46× |

Five NPD queries and one OWL2Bench query fall outside the exact bag-agreement sets:

- **NPD:** `npd.ql-record.json` establishes exact bag agreement on 26 of 31 queries with a 69.91× geomean speedup against Ontop 5.5.0. Four queries (`q15`, `q17`, `q18`, and `q19`) return identical row counts (892, 36, 76, and 7) with different result bags, and `q12` returns 70 rows in Sparkles (64.9 ms) versus 69,664 rows in Ontop (47.46 s).
- **OWL2Bench `q20`:** Sparkles QL rewriting returns extra reflexive self-pairs under `hasSameHomeTownWith` (6,490 vs 2,825 rows at 1 university and 41,079 vs 17,904 rows at 5 universities). Because this is a known extra-row difference, `q20` is excluded from both OWL2Bench geomeans.

The immutable run records are [lubm.ql-record.json](reasoning/runs/2026-12-28-forge-27b2cd3/lubm.ql-record.json), [npd.ql-record.json](reasoning/runs/2026-12-28-forge-27b2cd3/npd.ql-record.json), [owl2bench-1.ql-record.json](reasoning/runs/2026-12-28-forge-27b2cd3/owl2bench-1.ql-record.json), and [owl2bench-5.ql-record.json](reasoning/runs/2026-12-28-forge-27b2cd3/owl2bench-5.ql-record.json).

## Materialized LUBM queries, RDFS and incremental updates

Once materialized, all five SPARQL engines return identical answers across all 14 LUBM(100) queries over the 24.3M-triple closure. Small incremental 1,000-triple updates on a 13.1M-triple LUBM graph settle in 40.5 ms under OWL 2 RL and 18 ms under RDFS at 16 threads on the reference host.

See [LUBM(100) queries](reasoning/RESULTS.md#lubm100), [small incremental runs](reasoning/RESULTS.md#small-incremental-runs), [RDFS against Nemo](reasoning/RESULTS.md#against-nemo), and [query-time reasoning latency](reasoning/RESULTS.md#query-time-reasoning-latency) for complete tables and provenance records.
