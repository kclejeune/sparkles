---
description: Published OWL 2 RL materialization results against Nemo and OWL 2 QL query-rewriting results against Ontop on quiet forge.
---

# OWL 2 RL and QL

This benchmark measures rule-based forward chaining (OWL 2 RL and RDFS) on university benchmarks (LUBM, OWL2Bench) and query-time ontology rewriting (OWL 2 QL) on LUBM, NPD, and OWL2Bench. All `forge` results below ran on the quiet Intel Core i5-13500 benchmark host (20 logical CPUs, 15.6 GiB RAM).

On `forge`, Sparkles finishes LUBM(100) RL closure in 21.08 s at 20 threads versus 305.34 s total for single-threaded Nemo 0.10.1 (using 3,085 vs 4,235 MiB RAM) and beats Ontop 5.5.0 on verified LUBM (14/14, 25.58x geomean) and NPD (26/31 exact bags, 71.35x geomean) QL queries. Nemo uses less peak RAM on smaller RL inputs and on OWL2Bench(5) on Atlas (2,933 vs 9,808 MiB), and OWL2Bench `q20` is excluded from QL rankings for extra reflexive rows.

[Comparison methods](reference/README.md) · [Full reasoning report](reasoning/RESULTS.md) · [Methodology](reasoning/README.md)

## OWL 2 RL materialization against Nemo 0.10.1

Quiet `forge` medians over three rounds on build `c02d0ffd8` compare `sparkles infer --full` from a loaded store against single-threaded Nemo 0.10.1 using aligned OWL 2 RL rules. Nemo's total time includes importing N-Triples and exporting derived facts, while `Nemo reasoning` isolates rule evaluation. Every workload produced 100% triple-for-triple identical closures with zero unexplained differences.

| Workload | Host | Derived triples | Sparkles 20T (s) | Sparkles 1T (s) | Nemo total (s) | Nemo reasoning (s) | Speedup vs Nemo | Peak RSS, Nemo / Sparkles 20T | Incr. 1% ins / del (s) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| LUBM(10) | `forge` | 1,038,100 | **1.68** | 2.29 | 27.28 | 18.66 | 16.2× | **437** / 810 MiB | 0.24 / 0.37 |
| OWL2Bench(1) | `forge` | 1,400,688 | **0.83** | 0.86 | 19.59 | 17.39 | **23.6×** | **132** / 549 MiB | 0.42 / 0.62 |
| LUBM(100) | `forge` | 10,907,379 | **21.08** | 33.13 | 305.34 | 204.41 | 14.5× | 4,235 / **3,085** MiB | — |
| OWL2Bench(5) | Atlas (15,620 MiB, 13 GiB cap) | 52,966,139 | **55.0** | 72.0 | 752.8 | 680.0 | 13.7× | **2,933** / 9,808 MiB | — |

Base triple counts on `forge` are 1,272,868 (LUBM(10)), 54,815 (OWL2Bench(1)) and 13,405,674 (LUBM(100)). On LUBM(100) on `forge`, Sparkles finishes 14.5× faster than Nemo total wall time and 9.7× faster than Nemo's reasoning phase alone, while using 27% less peak RAM at 3,085 MiB versus 4,235 MiB (3,045 MiB at 1 thread). On smaller inputs and OWL2Bench(5) on Atlas, Nemo uses less peak memory.

The immutable `forge` run records are [lubm-10.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-10.rl-reference.json), [owl2bench-1.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-1.rl-reference.json) and [lubm-100.rl-reference.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm-100.rl-reference.json).

## OWL 2 QL query answering against Ontop 5.5.0

Quiet `forge` cold-process wall timings (4 Rayon threads, 12 GiB memory limit, 60 s query timeout, `ontop.existentialReasoning=true`) compare Sparkles' OWL 2 QL rewriter against Ontop 5.5.0 over H2. Headline speedups cover only the queries with exact bag agreement in each suite.

| Suite | Exact bag agreement | Queries timed | Sparkles total (s) | Ontop total (s) | Sparkles median (ms) | Ontop median (ms) | Geomean speedup |
|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM | 14 / 14 | 14 | **1.25** | 30.17 | **64.2** | 2,119.0 | 25.58× |
| NPD (exact bag match) | 26 / 31 | 26 | **1.67** | 119.43 | **64.4** | 4,598.6 | **71.35×** |
| OWL2Bench(1) (excl. `q20`) | 9 / 10 | 9 | **0.58** | 22.73 | **64.4** | 2,519.9 | 39.16× |
| OWL2Bench(5) (excl. `q20`) | 9 / 10 | 9 | **1.03** | 20.98 | **114.6** | 2,268.8 | 20.16× |

Five NPD queries and one OWL2Bench query fall outside the exact bag-agreement sets above.

- On NPD, `npd.record.json` establishes exact bag agreement on 26 of 31 queries with a 71.35× geomean speedup. Four additional queries (`q15`, `q17`, `q18` and `q19`) return identical row counts (892, 36, 76 and 7) with different result bags in the record, and `q12` returns 70 rows in Sparkles (64.4 ms) versus 69,664 rows in Ontop 5.5.0 (47.46 s).
- On OWL2Bench `q20`, Sparkles QL rewriting returns extra reflexive self-pairs under `hasSameHomeTownWith` (6,490 vs 2,825 rows at 1 university and 41,079 vs 17,904 rows at 5 universities). Because this is a known extra-row difference in Sparkles QL rewriting, `q20` is excluded from both OWL2Bench geomeans.

The immutable `forge` run records are [lubm.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/lubm.record.json), [npd.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/npd.record.json), [owl2bench-1.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-1.record.json) and [owl2bench-5.record.json](reasoning/runs/2026-12-15-rl-ql-forge-c02d0ffd8/owl2bench-5.record.json).

## Materialized LUBM queries, RDFS and incremental updates

Once materialized, all five SPARQL engines return identical answers across all 14 LUBM(100) queries over the 24.3M-triple closure. Small incremental 1,000-triple updates on a 13.1M-triple LUBM graph settle in 40.5 ms under OWL 2 RL and 18 ms under RDFS on `forge` (16 threads).

See [LUBM(100) queries](reasoning/RESULTS.md#lubm100), [small incremental runs](reasoning/RESULTS.md#small-incremental-runs), [RDFS against Nemo](reasoning/RESULTS.md#against-nemo) and [query-time reasoning latency](reasoning/RESULTS.md#query-time-reasoning-latency) for the complete tables and provenance records.
