---
description: Published OWL 2 RL materialization results against Nemo and OWL 2 QL query-rewriting results against Ontop on quiet forge.
---

# OWL 2 RL and QL

Sparkles supports forward-chaining OWL 2 RL and RDFS materialization with incremental maintenance alongside query-time OWL 2 QL rewriting. All `forge` results below ran on the quiet Intel Core i5-13500 benchmark host (20 logical CPUs, 15.6 GiB RAM).

[Comparison methods](reference/README.md) · [Full reasoning report](reasoning/RESULTS.md) · [Methodology](reasoning/README.md)

## OWL 2 RL materialization against Nemo 0.10.1

Quiet `forge` medians over three rounds on build `c02d0ffd8` compare `sparkles infer --full` from a loaded store against single-threaded Nemo 0.10.1 using aligned OWL 2 RL rules. Nemo's total time includes importing N-Triples and exporting derived facts, while `Nemo reasoning` isolates rule evaluation. Every workload produced 100% triple-for-triple identical closures with zero unexplained differences.

| Workload | Host | Base triples | Derived triples | Nemo total (s) | Nemo reasoning (s) | Sparkles 1T (s) | Sparkles 20T (s) | Speedup vs Nemo | Peak RSS, Nemo / Sparkles 20T | Incremental 1% ins / del (s) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| LUBM(10) | `forge` | 1,272,868 | 1,038,100 | 27.28 | 18.66 | 2.29 | 1.68 | 16.2× | 437 / 810 MiB | 0.24 / 0.37 |
| OWL2Bench(1) | `forge` | 54,815 | 1,400,688 | 19.59 | 17.39 | 0.86 | 0.83 | 23.6× | 132 / 549 MiB | 0.42 / 0.62 |
| LUBM(100) | `forge` | 13,405,674 | 10,907,379 | 305.34 | 204.41 | 33.13 | 21.08 | 14.5× | 4,235 / 3,085 MiB | — |
| OWL2Bench(5) | `atlas` (24 GiB) | — | 52,966,139 | 752.8 | 680.0 | 72.0 | 55.0 | 13.7× | 2,933 / 9,808 MiB | — |

On LUBM(100) on `forge`, Sparkles finishes 14.5× faster than Nemo total wall time (9.7× faster than Nemo's reasoning phase alone) while using 27% less peak RAM (3,085 MiB vs 4,235 MiB; 3,045 MiB at 1 thread). On smaller inputs and OWL2Bench(5) on `atlas`, Nemo uses less peak memory.

Immutable `forge` run records: [lubm-10.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-10.rl-reference.json), [owl2bench-1.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-1.rl-reference.json) and [lubm-100.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-100.rl-reference.json).

## OWL 2 QL query answering against Ontop 5.5.0

Quiet `forge` cold-process wall timings (4 Rayon threads, 12 GiB memory limit, 60 s query timeout, `ontop.existentialReasoning=true`) compare Sparkles' OWL 2 QL rewriter against Ontop 5.5.0 over H2. Headline speedups cover only the semantically agreeing queries in each suite.

| Suite | Semantic agreement | Queries timed | Sparkles total (s) | Ontop total (s) | Sparkles median (ms) | Ontop median (ms) | Geomean speedup |
|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM | 14 / 14 | 14 | 1.25 | 30.17 | 64.2 | 2,119.0 | 25.58× |
| NPD (excl. `q12`) | 30 / 31 | 30 | 1.93 | 137.23 | 64.4 | 4,525.1 | 71.00× |
| OWL2Bench(1) (excl. `q20`) | 9 / 10 | 9 | 0.58 | 22.73 | 64.4 | 2,519.9 | 39.16× |
| OWL2Bench(5) (excl. `q20`) | 9 / 10 | 9 | 1.03 | 20.98 | 114.7 | 2,268.8 | 20.16× |

Two query-level differences are excluded from the headline geomeans above:

- On NPD `q12`, wellbore `1/3-10` has a single `coresTotalLength` triple in the ground-truth NPD graph. Sparkles returns the exact 70 rows in 64.4 ms, whereas Ontop 5.5.0 suffers a `UNION + BIND` SQL-rewriting Cartesian product that returns 69,664 rows in 47.46 s. Excluding `q12` prevents Ontop's Cartesian blow-up from inflating the NPD speedup; `q15`, `q17`, `q18` and `q19` return identical row counts with lexical literal formatting differences and are included in the 30-query semantic-agreement geomean (26 byte-identical bag matches give 71.35×).
- On OWL2Bench `q20`, Sparkles QL rewriting returns extra reflexive self-pairs under `hasSameHomeTownWith` (6,490 vs 2,825 rows at 1 university; 41,079 vs 17,904 rows at 5 universities). This is a known extra-row difference in Sparkles QL rewriting, so `q20` is excluded from both OWL2Bench geomeans.

Immutable `forge` run records: [lubm.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm.record.json), [npd.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/npd.record.json), [owl2bench-1.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-1.record.json) and [owl2bench-5.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-5.record.json).

## Materialized LUBM queries, RDFS and incremental updates

Once materialized, all five SPARQL engines return identical answers across all 14 LUBM(100) queries over the 24.3M-triple closure. Small incremental 1,000-triple updates on a 13.1M-triple LUBM graph settle in 40.5 ms under OWL 2 RL and 18 ms under RDFS on `forge` (16 threads).

See [LUBM(100) queries](reasoning/RESULTS.md#lubm100), [small incremental runs](reasoning/RESULTS.md#small-incremental-runs), [RDFS against Nemo](reasoning/RESULTS.md#against-nemo) and [query-time reasoning latency](reasoning/RESULTS.md#query-time-reasoning-latency) for the complete tables and provenance records.
